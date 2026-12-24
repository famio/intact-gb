use crate::printer::WIDTH;
use crate::{Cartridge, GameBoy, Model};

fn packet(command: u8, data: &[u8]) -> Vec<u8> {
    let mut bytes = vec![0x88, 0x33, command, 0, data.len() as u8, (data.len() >> 8) as u8];
    bytes.extend_from_slice(data);
    let sum = bytes[2..].iter().fold(0u16, |sum, &b| sum.wrapping_add(b as u16));
    bytes.extend_from_slice(&[sum as u8, (sum >> 8) as u8, 0, 0]);
    bytes
}

// A game that prints a 160x16 picture, top half colour 1 and bottom half colour 3, then asks
// for the status until the printer is done: each byte's reply goes from $C000 on, and $D000
// is set once the printer has said it is no longer printing.
fn rom() -> (Cartridge, usize) {
    let mut image = Vec::new();
    for colour in [1u8, 3] {
        for _ in 0..20 * 8 {
            image.extend_from_slice(&[0xFF * (colour & 1), 0xFF * (colour >> 1)]);
        }
    }
    let mut bytes = packet(1, &[]);
    bytes.extend(packet(4, &image));
    bytes.extend(packet(4, &[]));
    bytes.extend(packet(2, &[1, 0x13, 0xE4, 0x40]));
    let table = bytes.iter().map(|b| format!("${b:02X}")).collect::<Vec<_>>().join(", ");
    let status = packet(0xF, &[]).iter().map(|b| format!("${b:02X}")).collect::<Vec<_>>().join(", ");
    let source = format!(
        "SB equ $FF01
SC equ $FF02
    org $100
    nop
    jp main
    org $150
main:
    ld sp, $FFFE
    ld hl, packets
    ld de, $C000
    ld bc, {count}
    call send
poll:
    ld hl, status
    ld de, $C800
    ld bc, 10
    call send
    ld a, [$C809]
    bit 1, a
    jr nz, poll
    ld a, 1
    ld [$D000], a
done:
    jr done
; Sends bc bytes from hl, keeping each reply at de.
send:
    ld a, [hl+]
    ldh [SB], a
    ld a, $81
    ldh [SC], a
.wait:
    ldh a, [SC]
    bit 7, a
    jr nz, .wait
    ldh a, [SB]
    ld [de], a
    inc de
    dec bc
    ld a, b
    or c
    jr nz, send
    ret
status:
    db {status}
packets:
    db {table}
",
        count = bytes.len()
    );
    let mut rom = sm83_asm::assemble(&source).unwrap();
    rom.resize(0x8000, 0);
    rom[0x14D] = rom[0x134..0x14D]
        .iter()
        .fold(0u8, |x, &b| x.wrapping_sub(b).wrapping_sub(1));
    (Cartridge::new(rom).unwrap(), bytes.len())
}

fn run(printer: bool) -> (GameBoy, usize) {
    let (cartridge, count) = rom();
    let mut gb = GameBoy::new(48_000);
    gb.insert(cartridge, Model::Dmg).unwrap();
    gb.set_printer(printer);
    for _ in 0..600 {
        gb.run_frame();
        if gb.machine.load(0xD000) == 1 {
            break;
        }
    }
    (gb, count)
}

#[test]
fn prints_what_a_game_sends() {
    let (mut gb, count) = run(true);
    assert_eq!(gb.machine.load(0xD000), 1, "the printer never finished");
    let replies: Vec<u8> = (0..count as u16).map(|i| gb.machine.load(0xC000 + i)).collect();
    // Init, data, empty data, print: each packet's ack and status.
    let ends: Vec<(u8, u8)> = [10, 10 + 650, 10 + 650 + 10, count]
        .iter()
        .map(|&end| (replies[end - 2], replies[end - 1]))
        .collect();
    assert_eq!(ends, [(0x81, 0x00), (0x81, 0x00), (0x81, 0x08), (0x81, 0x08)]);
    assert_eq!(gb.machine.load(0xC808), 0x81);
    assert_eq!(gb.machine.load(0xC809), 0x04);
    let sheet = gb.take_printout().expect("a printout");
    assert_eq!(sheet.height(), 16);
    assert!(sheet.shades[..WIDTH * 8].iter().all(|&s| s == 1));
    assert!(sheet.shades[WIDTH * 8..].iter().all(|&s| s == 3));
    assert!(gb.take_printout().is_none());
}

#[test]
fn nothing_answers_without_the_printer() {
    let (mut gb, _) = run(false);
    assert_eq!(gb.machine.load(0xD000), 0);
    assert_eq!(gb.machine.load(0xC008), 0xFF);
    assert!(gb.take_printout().is_none());
}

#[test]
fn a_state_taken_mid_packet_prints_once_loaded() {
    let (cartridge, _) = rom();
    let mut gb = GameBoy::new(48_000);
    gb.insert(cartridge, Model::Dmg).unwrap();
    gb.set_printer(true);
    // Partway into the data packet.
    for _ in 0..20 {
        gb.run_frame();
    }
    // Partway into the data packet.
    assert!(gb.machine.printer.as_ref().unwrap().mid_packet());
    let mut state = Vec::new();
    gb.save_state(&mut state).unwrap();
    for _ in 0..600 {
        gb.run_frame();
    }
    assert!(gb.take_printout().is_some());
    gb.load_state(&state).unwrap();
    for _ in 0..600 {
        gb.run_frame();
        if gb.machine.load(0xD000) == 1 {
            break;
        }
    }
    assert_eq!(gb.machine.load(0xD000), 1);
    assert_eq!(gb.take_printout().map(|sheet| sheet.height()), Some(16));
}
