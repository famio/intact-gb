use std::collections::VecDeque;

use crate::cpu::Bus;
use crate::link::{LinkSlot, LinkedPair};
use crate::{Cartridge, GameBoy, Model, StateError};

const COUNT: usize = 48;
const MASTER_SEED: u8 = 0x5A;
const SLAVE_SEED: u8 = 0xC3;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Wait {
    Poll,
    Halt,
    // Polls, having written DIV, which moves the serial clock.
    PollDiv,
}

// Exchanges COUNT bytes, the Nth `seed ^ N`, logging each byte shifted in from $C000 and
// setting $C100 once done.
fn rom(control: u8, seed: u8, wait: Wait) -> Cartridge {
    let wait = match wait {
        Wait::Poll => ".wait:\n ldh a, [SC]\n bit 7, a\n jr nz, .wait",
        Wait::Halt => " ei\n halt\n nop\n di",
        Wait::PollDiv => " ldh [DIV], a\n.wait:\n ldh a, [SC]\n bit 7, a\n jr nz, .wait",
    };
    let source = format!(
        "SB equ $FF01
SC equ $FF02
DIV equ $FF04
IF equ $FF0F
IE equ $FFFF
    org $58
    reti
    org $100
    nop
    jp main
    org $150
main:
    ld sp, $FFFE
    ld hl, $C000
    ld b, 0
    ld a, 8
    ldh [IE], a
next:
    ld a, b
    xor {seed}
    ldh [SB], a
    xor a
    ldh [IF], a
    ld a, {control}
    ldh [SC], a
{wait}
    ldh a, [SB]
    ld [hl+], a
    ld c, 40
.delay:
    dec c
    jr nz, .delay
    inc b
    ld a, b
    cp {COUNT}
    jr nz, next
    ld a, 1
    ld [$C100], a
done:
    jr done
"
    );
    let mut rom = sm83_asm::assemble(&source).unwrap();
    rom.resize(0x8000, 0);
    rom[0x14D] = rom[0x134..0x14D]
        .iter()
        .fold(0u8, |x, &b| x.wrapping_sub(b).wrapping_sub(1));
    Cartridge::new(rom).unwrap()
}

fn running(cartridge: Cartridge, model: Model) -> (GameBoy, LinkSlot) {
    let mut gb = GameBoy::new(48_000);
    gb.insert(cartridge, model).unwrap();
    let slot = gb.serial().connect();
    (gb, slot)
}

fn log(gb: &GameBoy) -> Vec<u8> {
    (0..COUNT as u16).map(|i| gb.machine.load(0xC000 + i)).collect()
}

fn done(gb: &GameBoy) -> bool {
    gb.machine.load(0xC100) == 1
}

fn expected(seed: u8) -> Vec<u8> {
    (0..COUNT as u8).map(|i| i ^ seed).collect()
}

enum Message {
    Master(u32, u8),
    Reply(u32, u8),
}

// Two Game Boys over a line that takes `delay` frames each way, the slave answering as soon
// as a byte reaches it armed: frames run until both are done, or `frames` pass.
fn exchange(master: Wait, slave: Wait, delay: usize, model: Model, frames: usize) -> usize {
    let (mut m, _) = running(rom(0x81, MASTER_SEED, master), model);
    let (mut s, slot) = running(rom(0x80, SLAVE_SEED, slave), model);
    let mut line: VecDeque<(usize, Message)> = VecDeque::new();
    let mut held: Option<(u32, u8)> = None;
    for frame in 0..frames {
        let mut carry = |m: &mut GameBoy, line: &mut VecDeque<(usize, Message)>| {
            while line.front().is_some_and(|&(due, _)| due <= frame) {
                match line.pop_front().unwrap().1 {
                    Message::Master(sent, byte) => held = Some((sent, byte)),
                    Message::Reply(sent, byte) => m.serial().reply(sent, byte),
                }
            }
            if let Some((sent, byte)) = held
                && let Some(reply) = slot.answer(byte)
            {
                line.push_back((frame + delay, Message::Reply(sent, reply)));
                held = None;
            }
        };
        carry(&mut m, &mut line);
        // A master waits within its frame on a line that answers at once.
        loop {
            let ended = m.run_frame();
            if let Some((sent, byte)) = m.serial().take_outgoing() {
                line.push_back((frame + delay, Message::Master(sent, byte)));
            }
            if ended || delay > 0 {
                break;
            }
            carry(&mut m, &mut line);
            carry(&mut m, &mut line);
            if m.serial_status().awaiting_reply {
                break;
            }
        }
        s.run_frame();
        carry(&mut m, &mut line);
        if done(&m) && done(&s) {
            assert_eq!(log(&m), expected(SLAVE_SEED), "what the master shifted in");
            assert_eq!(log(&s), expected(MASTER_SEED), "what the slave shifted in");
            return frame + 1;
        }
    }
    panic!(
        "not done in {frames} frames: master {:02X?}, slave {:02X?}",
        log(&m),
        log(&s)
    );
}

#[test]
fn linked_game_boys_exchange_every_byte() {
    for model in [Model::Dmg, Model::Cgb] {
        for (master, slave) in [
            (Wait::Poll, Wait::Poll),
            (Wait::Halt, Wait::Halt),
            (Wait::PollDiv, Wait::Poll),
            (Wait::Poll, Wait::Halt),
        ] {
            for delay in [0, 1, 3] {
                exchange(master, slave, delay, model, 60 * 30);
            }
        }
    }
}

#[test]
fn a_line_that_answers_at_once_takes_about_a_frame_a_byte() {
    let frames = exchange(Wait::Poll, Wait::Poll, 0, Model::Dmg, 60 * 30);
    assert!(frames <= COUNT + 2, "{frames} frames");
}

#[test]
fn a_master_waits_for_its_reply_without_finishing_the_frame() {
    let (mut m, _) = running(rom(0x81, MASTER_SEED, Wait::Poll), Model::Dmg);
    assert!(!m.run_frame());
    let (sent, byte) = m.serial().take_outgoing().unwrap();
    assert_eq!((sent, byte), (1, MASTER_SEED));
    let at = m.machine.now();
    assert!(!m.run_frame(), "it ran on without the reply");
    assert_eq!(m.machine.now(), at);
    assert!(m.save_snapshot(&mut Vec::new()) == Err(StateError::NotRunning));
    m.serial().reply(sent + 1, 0x00);
    assert!(m.serial_status().awaiting_reply, "a reply to another transfer ended it");
    m.serial().reply(sent, SLAVE_SEED);
    assert!(!m.serial_status().awaiting_reply);
    while !m.run_frame() {
        let (sent, _) = m.serial().take_outgoing().unwrap();
        m.serial().reply(sent, 0);
    }
    assert_eq!(m.machine.load(0xC000), SLAVE_SEED);
}

#[test]
fn a_master_stops_within_an_instruction_of_its_transfer_s_end() {
    for wait in [Wait::Poll, Wait::Halt, Wait::PollDiv] {
        let (mut linked, _) = running(rom(0x81, MASTER_SEED, wait), Model::Dmg);
        let mut alone = GameBoy::new(48_000);
        alone.insert(rom(0x81, MASTER_SEED, wait), Model::Dmg).unwrap();
        assert!(!linked.run_frame());
        alone.run_frame();
        // Where the unlinked transfer ended: its interrupt flag rose then.
        let mut ended = None;
        let mut probe = GameBoy::new(48_000);
        probe.insert(rom(0x81, MASTER_SEED, wait), Model::Dmg).unwrap();
        let mut started = false;
        while ended.is_none() {
            probe.run_dots(4);
            let busy = probe.machine.load(0xFF02) & 0x80 != 0;
            started |= busy;
            if started && !busy {
                ended = Some(probe.machine.now());
            }
        }
        let (at, ended) = (linked.machine.now(), ended.unwrap());
        assert!(at <= ended + 6 * 4 + 4, "{wait:?}: stopped at {at}, ended at {ended}");
    }
}

#[test]
fn an_unlinked_transfer_shifts_in_ones_as_before() {
    let mut gb = GameBoy::new(48_000);
    gb.insert(rom(0x81, MASTER_SEED, Wait::Poll), Model::Dmg).unwrap();
    for _ in 0..30 {
        assert!(gb.run_frame());
    }
    assert!(done(&gb));
    assert_eq!(log(&gb), vec![0xFF; COUNT]);
}

#[test]
fn unlinking_ends_a_waiting_transfer_with_ones() {
    let (mut m, _) = running(rom(0x81, MASTER_SEED, Wait::Halt), Model::Cgb);
    assert!(!m.run_frame());
    m.serial().disconnect();
    assert!(m.run_frame());
    assert_eq!(m.machine.load(0xC000), 0xFF);
    m.save_snapshot(&mut Vec::new()).unwrap();
}

#[test]
fn a_halted_slave_wakes_for_the_byte_taken_between_frames() {
    let (mut s, slot) = running(rom(0x80, SLAVE_SEED, Wait::Halt), Model::Dmg);
    s.run_frame();
    assert!(slot.armed());
    assert_eq!(slot.answer(0x42), Some(SLAVE_SEED));
    assert!(!slot.armed());
    assert_eq!(slot.answer(0x43), None, "answered twice");
    s.run_frame();
    assert_eq!(s.machine.load(0xC000), 0x42);
    assert!(slot.armed(), "the next byte was not armed");
}

#[test]
fn a_slave_arms_what_it_writes_after_starting() {
    let (mut s, slot) = running(rom(0x80, SLAVE_SEED, Wait::Poll), Model::Dmg);
    s.run_frame();
    Bus::write(&mut s.machine, 0xFF01, 0x99);
    assert_eq!(slot.answer(0x10), Some(0x99));
    // The write that follows the exchange lands on the byte shifted in.
    Bus::write(&mut s.machine, 0xFF01, 0x77);
    assert_eq!(s.machine.load(0xFF01), 0x77);
    assert_eq!(s.machine.load(0xFF02) & 0x80, 0);
}

#[test]
fn a_state_loaded_while_linked_stays_linked() {
    let (mut s, slot) = running(rom(0x80, SLAVE_SEED, Wait::Poll), Model::Dmg);
    s.run_frame();
    let mut state = Vec::new();
    s.save_snapshot(&mut state).unwrap();
    s.load_snapshot(&state).unwrap();
    assert!(slot.armed());
    assert_eq!(slot.answer(0x31), Some(SLAVE_SEED));
    s.run_frame();
    assert_eq!(s.machine.load(0xC000), 0x31);
}


// Both Game Boys wait within their frames for each other over a line that answers at once:
// frames run until both are done.
fn exchange_waiting(master: Wait, slave: Wait, model: Model) -> usize {
    let (mut m, _) = running(rom(0x81, MASTER_SEED, master), model);
    let (mut s, slot) = running(rom(0x80, SLAVE_SEED, slave), model);
    let mut held: Option<(u32, u8)> = None;
    for frame in 0..60 * 30 {
        let (mut m_ended, mut s_ended) = (false, false);
        s.serial().set_waits(true);
        while !(m_ended && s_ended) {
            let before = (m.machine.now(), s.machine.now(), held);
            if !m_ended {
                m_ended = m.run_frame();
                held = m.serial().take_outgoing().or(held);
            }
            if let Some((sent, byte)) = held
                && let Some(reply) = slot.answer(byte)
            {
                m.serial().reply(sent, reply);
                held = None;
            }
            if !s_ended {
                s_ended = s.run_frame();
            }
            if (m.machine.now(), s.machine.now(), held) == before {
                // Nothing moves: the slave lets its wait go and the master waits on.
                s.serial().set_waits(false);
                if !s_ended {
                    s.run_frame();
                }
                break;
            }
        }
        if done(&m) && done(&s) {
            assert_eq!(log(&m), expected(SLAVE_SEED), "what the master shifted in");
            assert_eq!(log(&s), expected(MASTER_SEED), "what the slave shifted in");
            return frame + 1;
        }
    }
    panic!("not done: master {:02X?}, slave {:02X?}", log(&m), log(&s));
}

#[test]
fn a_slave_that_waits_for_each_byte_exchanges_many_a_frame() {
    for model in [Model::Dmg, Model::Cgb] {
        for (master, slave) in [
            (Wait::Poll, Wait::Poll),
            (Wait::Halt, Wait::Halt),
            (Wait::PollDiv, Wait::Poll),
            (Wait::Poll, Wait::Halt),
        ] {
            let frames = exchange_waiting(master, slave, model);
            assert!(frames <= COUNT / 4, "{frames} frames for {COUNT} bytes");
        }
    }
}

#[test]
fn a_parked_slave_runs_on_once_let_go() {
    let (mut s, slot) = running(rom(0x80, SLAVE_SEED, Wait::Poll), Model::Dmg);
    s.serial().set_waits(true);
    assert!(!s.run_frame());
    let status = s.serial_status();
    assert!(status.awaiting_clock && !status.clocked);
    let at = s.machine.now();
    assert!(!s.run_frame(), "it ran on while parked");
    assert_eq!(s.machine.now(), at);
    assert_eq!(slot.answer(0x42), Some(SLAVE_SEED));
    assert!(s.serial_status().clocked);
    assert!(!s.run_frame(), "it took the byte and parked again on the next");
    assert_eq!(s.serial_status().received, 1);
    s.serial().set_waits(false);
    assert!(!s.serial_status().awaiting_clock);
    assert!(s.run_frame());
    assert_eq!(s.machine.load(0xC000), 0x42);
}

#[test]
fn a_frame_that_ends_parked_still_saves() {
    let (mut s, _slot) = running(rom(0x80, SLAVE_SEED, Wait::Poll), Model::Dmg);
    s.serial().set_waits(true);
    while !s.serial_status().awaiting_clock {
        s.run_frame();
    }
    // Ended by hand where it parked, as when the arm pays the frame's last dots.
    s.frame_start = None;
    assert!(s.save_snapshot(&mut Vec::new()).is_ok());
}

fn alone(control: u8, seed: u8, wait: Wait, model: Model) -> GameBoy {
    let mut gb = GameBoy::new(48_000);
    gb.insert(rom(control, seed, wait), model).unwrap();
    gb
}

#[test]
fn a_pair_exchanges_every_byte_whichever_clocks() {
    for model in [Model::Dmg, Model::Cgb] {
        for (master, slave) in [
            (Wait::Poll, Wait::Poll),
            (Wait::Halt, Wait::Halt),
            (Wait::PollDiv, Wait::Poll),
            (Wait::Poll, Wait::Halt),
        ] {
            let m = || alone(0x81, MASTER_SEED, master, model);
            let s = || alone(0x80, SLAVE_SEED, slave, model);
            for (mut pair, at) in [(LinkedPair::new(m(), s()), 0), (LinkedPair::new(s(), m()), 1)] {
                let mut frames = 0;
                while !pair.games.iter().all(done) {
                    pair.run_frame();
                    assert!(pair.games.iter().all(|gb| !gb.mid_frame()));
                    frames += 1;
                    assert!(frames <= COUNT / 4, "{master:?} {slave:?} {model:?}");
                }
                assert_eq!(log(&pair.games[at]), expected(SLAVE_SEED), "the master's");
                assert_eq!(log(&pair.games[1 - at]), expected(MASTER_SEED), "the slave's");
            }
        }
    }
}

#[test]
fn a_pair_exchanges_as_fast_once_one_has_long_waited() {
    let slave = alone(0x80, SLAVE_SEED, Wait::Poll, Model::Dmg);
    let mut pair = LinkedPair::new(GameBoy::new(48_000), slave);
    for _ in 0..10 {
        pair.run_frame();
    }
    pair.games[0].insert(rom(0x81, MASTER_SEED, Wait::Poll), Model::Dmg).unwrap();
    for _ in 0..COUNT / 4 {
        pair.run_frame();
    }
    assert_eq!(log(&pair.games[0]), expected(SLAVE_SEED));
    assert_eq!(log(&pair.games[1]), expected(MASTER_SEED));
}

#[test]
fn a_pair_runs_on_when_no_one_or_both_clock() {
    for control in [0x80, 0x81] {
        let gb = |seed| alone(control, seed, Wait::Poll, Model::Dmg);
        let mut pair = LinkedPair::new(gb(MASTER_SEED), gb(SLAVE_SEED));
        for _ in 0..30 {
            pair.run_frame();
        }
        for gb in &pair.games {
            // Both clocking, each finds the other not ready; with neither, both still wait.
            assert_eq!(done(gb), control == 0x81);
            if control == 0x81 {
                assert_eq!(log(gb), vec![0xFF; COUNT]);
            }
        }
    }
}

#[test]
fn a_pair_carries_on_after_a_state_or_a_cartridge_changes_and_apart() {
    let mut pair = LinkedPair::new(
        alone(0x81, MASTER_SEED, Wait::Poll, Model::Dmg),
        alone(0x80, SLAVE_SEED, Wait::Poll, Model::Dmg),
    );
    let mut states = [Vec::new(), Vec::new()];
    for (gb, state) in pair.games.iter().zip(&mut states) {
        gb.save_state(state).unwrap();
    }
    for _ in 0..COUNT {
        pair.run_frame();
    }
    assert!(pair.games.iter().all(done));
    for (gb, state) in pair.games.iter_mut().zip(&states) {
        gb.load_state(state).unwrap();
        assert!(!done(gb));
    }
    for _ in 0..COUNT {
        pair.run_frame();
    }
    assert_eq!(log(&pair.games[0]), expected(SLAVE_SEED));
    assert_eq!(log(&pair.games[1]), expected(MASTER_SEED));
    // One with no cartridge in leaves the other an empty port.
    pair.games[1] = GameBoy::new(48_000);
    pair.games[0].insert(rom(0x81, MASTER_SEED, Wait::Poll), Model::Dmg).unwrap();
    for _ in 0..30 {
        pair.run_frame();
    }
    assert_eq!(log(&pair.games[0]), vec![0xFF; COUNT]);
    // One put in its place is linked as the first was.
    pair.games[1] = alone(0x80, SLAVE_SEED, Wait::Poll, Model::Dmg);
    pair.games[0].insert(rom(0x81, MASTER_SEED, Wait::Poll), Model::Dmg).unwrap();
    for _ in 0..COUNT / 4 {
        pair.run_frame();
    }
    assert_eq!(log(&pair.games[0]), expected(SLAVE_SEED));
    assert!(pair.games.iter().all(|gb| gb.machine.infrared.linked));
    let [mut first, second] = pair.into_games();
    assert!(first.run_frame());
    assert!(second.link.is_none() && !second.machine.infrared.linked);
}

#[test]
fn a_pair_keeps_each_other_s_light_as_cartridges_and_states_change() {
    // The slave's program leaves the infrared port alone.
    let game = || alone(0x80, SLAVE_SEED, Wait::Poll, Model::Cgb);
    let color = || {
        let mut rom = rom(0x80, SLAVE_SEED, Wait::Poll).rom().to_vec();
        rom[0x143] = 0xC0;
        rom[0x14D] = rom[0x134..0x14D]
            .iter()
            .fold(0u8, |x, &b| x.wrapping_sub(b).wrapping_sub(1));
        Cartridge::new(rom).unwrap()
    };
    let mut pair = LinkedPair::new(game(), game());
    for gb in &mut pair.games {
        gb.insert(color(), Model::Cgb).unwrap();
    }
    let lit = |pair: &LinkedPair| [0, 1].map(|i| pair.games[i].machine.infrared.lit());
    pair.games[0].machine.store_now(0xFF56, 0x01);
    pair.run_frame();
    assert_eq!(lit(&pair), [false, true]);
    let states = [0, 1].map(|i| {
        let mut state = Vec::new();
        pair.games[i].save_state(&mut state).unwrap();
        state
    });
    pair.games[0].insert(color(), Model::Cgb).unwrap();
    pair.run_frame();
    assert_eq!(lit(&pair), [false, false], "the new cartridge's LED is dark");
    for (gb, state) in pair.games.iter_mut().zip(&states) {
        gb.load_state(state).unwrap();
    }
    pair.run_frame();
    assert_eq!(lit(&pair), [false, true], "the state's LED is lit");
}
