use crate::cheat::Code;
use crate::{Cartridge, GameBoy, Model};

// An MBC5 ROM of four banks, each with its number times 0x11 at 0x123. From $0150 it copies
// $4123 to $C000 and $C010 to $C001, for ever.
fn cartridge() -> Cartridge {
    let mut rom = vec![0; 0x10000];
    rom[0x147] = 0x19;
    rom[0x148] = 0x01;
    rom[0x14D] = rom[0x134..0x14D]
        .iter()
        .fold(0u8, |x, &b| x.wrapping_sub(b).wrapping_sub(1));
    rom[0x100..0x103].copy_from_slice(&[0xC3, 0x50, 0x01]);
    rom[0x150..0x15F].copy_from_slice(&[
        0xFA, 0x23, 0x41, 0xEA, 0x00, 0xC0, 0xFA, 0x10, 0xC0, 0xEA, 0x01, 0xC0, 0xC3, 0x50, 0x01,
    ]);
    for bank in 1..4 {
        rom[bank * 0x4000 + 0x123] = bank as u8 * 0x11;
    }
    Cartridge::new(rom).unwrap()
}

fn running() -> GameBoy {
    let mut gb = GameBoy::new(48_000);
    gb.insert(cartridge(), Model::Dmg).unwrap();
    gb
}

fn after_frames(gb: &mut GameBoy) -> [u8; 2] {
    gb.run_frame();
    gb.run_frame();
    [gb.machine.load(0xC000), gb.machine.load(0xC001)]
}

fn codes(lines: &[&str]) -> Vec<Code> {
    lines.iter().map(|line| Code::parse(line).unwrap()).collect()
}

// Address $4123, value $99; GI 0xAE is 0x11 for a compare.
const GENIE: &str = "991-23B-A0E";

#[test]
fn a_genie_code_answers_for_the_rom_while_it_is_on() {
    let mut gb = running();
    assert_eq!(after_frames(&mut gb)[0], 0x11);
    gb.set_cheats(&codes(&[GENIE]));
    assert_eq!(after_frames(&mut gb)[0], 0x99);
    gb.set_cheats(&[]);
    assert_eq!(after_frames(&mut gb)[0], 0x11);
}

#[test]
fn a_genie_code_leaves_a_byte_other_than_its_compare() {
    let mut gb = running();
    // GI 0xBE is 0x15.
    gb.set_cheats(&codes(&["991-23B-B0E"]));
    assert_eq!(after_frames(&mut gb)[0], 0x11);
    gb.set_cheats(&codes(&["991-23B"]));
    assert_eq!(after_frames(&mut gb)[0], 0x99);
}

#[test]
fn a_shark_code_writes_its_byte_every_frame() {
    let mut gb = running();
    assert_eq!(after_frames(&mut gb)[1], 0x00);
    gb.set_cheats(&codes(&["017710C0", "015590FF"]));
    assert_eq!(after_frames(&mut gb)[1], 0x77);
    assert_eq!(gb.machine.load(0xFF90), 0x55);
}

#[test]
fn cheats_stay_on_through_a_loaded_state() {
    let mut gb = running();
    after_frames(&mut gb);
    let mut state = Vec::new();
    gb.save_snapshot(&mut state).unwrap();
    gb.set_cheats(&codes(&[GENIE, "017710C0"]));
    gb.load_snapshot(&state).unwrap();
    assert_eq!(after_frames(&mut gb), [0x99, 0x77]);
}

#[test]
fn another_cartridge_starts_without_cheats() {
    let mut gb = running();
    gb.set_cheats(&codes(&[GENIE, "017710C0"]));
    gb.insert(cartridge(), Model::Dmg).unwrap();
    assert_eq!(after_frames(&mut gb), [0x11, 0x00]);
}
