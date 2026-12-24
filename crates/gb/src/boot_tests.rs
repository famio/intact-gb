use crate::{BOOT_ROM, BootRom, CYCLES_PER_FRAME, Cartridge, GameBoy};

const LOGO: usize = 0x104;
const LOGO_LEN: usize = 48;

fn header_checksum(rom: &[u8]) -> u8 {
    rom[0x134..0x14D]
        .iter()
        .fold(0u8, |x, &b| x.wrapping_sub(b).wrapping_sub(1))
}

/// A ROM-only cartridge with an arbitrary logo bitmap and the given header checksum.
fn cartridge(checksum_zero: bool) -> Cartridge {
    let mut rom = vec![0; 0x8000];
    for (i, b) in rom[LOGO..LOGO + LOGO_LEN].iter_mut().enumerate() {
        *b = (i as u8).wrapping_mul(37) ^ 0x5A;
    }
    rom[0x134..0x13A].copy_from_slice(b"INTACT");
    if checksum_zero {
        while header_checksum(&rom) != 0 {
            rom[0x13A] = rom[0x13A].wrapping_add(1);
        }
    }
    rom[0x14D] = header_checksum(&rom);
    Cartridge::new(rom).unwrap()
}

fn booted(checksum_zero: bool) -> GameBoy {
    let mut gb = GameBoy::new(48_000);
    gb.insert(cartridge(checksum_zero), &BootRom::builtin()).unwrap();
    let limit = 10 * 60 * CYCLES_PER_FRAME as u64;
    while gb.machine.booting() || gb.cpu.regs.pc != 0x0100 {
        assert!(gb.machine.dots < limit, "the boot ROM did not hand over");
        gb.cpu.step(&mut gb.machine);
    }
    gb
}

fn skipped(checksum_zero: bool) -> GameBoy {
    let mut gb = GameBoy::new(48_000);
    gb.insert(cartridge(checksum_zero), crate::Model::Dmg)
        .unwrap();
    gb
}

// DIV, STAT and LY follow how long the boot took.
fn compared(addr: u16) -> bool {
    !matches!(addr, 0xFF04 | 0xFF41 | 0xFF44)
}

#[test]
fn boot_rom_matches_its_source() {
    let source = include_str!("../boot/dmg.asm");
    let assembled = sm83_asm::assemble(source).unwrap();
    assert!(
        assembled == BOOT_ROM,
        "boot/dmg.bin is stale: run `cargo run -p sm83-asm -- gb/boot/dmg.asm gb/boot/dmg.bin`"
    );
}

#[test]
fn boot_rom_hands_over_like_the_skip_path() {
    for checksum_zero in [false, true] {
        let (booted, skipped) = (booted(checksum_zero), skipped(checksum_zero));
        assert_eq!(
            booted.cpu.regs, skipped.cpu.regs,
            "checksum zero: {checksum_zero}"
        );
        for addr in (0xFF00..=0xFF7F).chain([0xFFFF]).filter(|&a| compared(a)) {
            assert_eq!(
                booted.machine.load(addr),
                skipped.machine.load(addr),
                "{addr:#06x}, checksum zero: {checksum_zero}"
            );
        }
        for addr in 0x8000..=0x9FFF {
            assert_eq!(
                booted.machine.load(addr),
                skipped.machine.load(addr),
                "{addr:#06x}"
            );
        }
        assert!(!booted.cpu.ime);
    }
}

#[test]
fn skip_path_flags_follow_the_header_checksum() {
    assert_eq!(skipped(false).cpu.regs.f, 0xB0);
    assert_eq!(skipped(true).cpu.regs.f, 0x80);
}

fn doubled(nibble: u8) -> u8 {
    (0..4)
        .filter(|bit| nibble >> (3 - bit) & 1 != 0)
        .fold(0, |row, bit| row | 0b11 << (6 - 2 * bit))
}

#[test]
fn boot_rom_unpacks_the_cartridge_logo() {
    let gb = booted(false);
    let rom = gb.cartridge().unwrap().rom();
    let vram = |addr: u16| gb.machine.load(addr);
    for tile in 0..24 {
        let pair = &rom[LOGO + 2 * tile..LOGO + 2 * tile + 2];
        let nibbles = [pair[0] >> 4, pair[0] & 15, pair[1] >> 4, pair[1] & 15];
        let expected: Vec<u8> = nibbles
            .iter()
            .flat_map(|&n| [doubled(n), 0, doubled(n), 0])
            .collect();
        let start = 0x8010 + 16 * tile as u16;
        let actual: Vec<u8> = (start..start + 16).map(vram).collect();
        assert_eq!(actual, expected, "tile {}", tile + 1);
    }
    for column in 0..12 {
        assert_eq!(vram(0x9904 + column), 1 + column as u8);
        assert_eq!(vram(0x9924 + column), 13 + column as u8);
    }
    assert_eq!(vram(0x9910), 25);
    assert_ne!((0x8190..0x81A0).map(vram).collect::<Vec<_>>(), [0; 16]);
}

#[test]
fn boot_rom_stays_mapped_until_a_non_zero_write() {
    use crate::cpu::Bus;
    use crate::machine::Machine;
    use crate::mbc::Mbc;
    let cart = cartridge(false);
    let first = cart.rom()[0];
    let entry = cart.rom()[0x100];
    let mut machine = Machine::new(
        crate::Chip::Dmg,
        Some(Mbc::new(cart).unwrap()),
        Some(&[0xAA; 0x100]),
    );
    assert_eq!(machine.load(0x0000), 0xAA);
    assert_eq!(machine.load(0x0100), entry);
    // A DMG has no KEY0 for its boot ROM to pick a mode with.
    machine.write(0xFF4C, 0x04);
    assert!(!machine.ppu.compatible);
    machine.write(0xFF50, 0);
    assert_eq!(machine.load(0x00FF), 0xAA);
    machine.write(0xFF50, 1);
    assert_eq!(machine.load(0x0000), first);
}

#[test]
fn boot_rom_unmaps_itself() {
    let gb = booted(false);
    assert_eq!(gb.machine.load(0x0000), gb.cartridge().unwrap().rom()[0]);
}

#[test]
fn run_frame_drives_the_boot_rom_into_the_game() {
    let mut gb = GameBoy::new(48_000);
    gb.insert(cartridge(false), &BootRom::builtin()).unwrap();
    for _ in 0..200 {
        gb.run_frame();
    }
    assert!(!gb.machine.booting());
}

/// Pitch from the zero crossings of the left channel.
fn pitch(samples: &[f32], rate: f64) -> f64 {
    let left: Vec<f32> = samples.iter().step_by(2).copied().collect();
    let crossings = left
        .windows(2)
        .filter(|w| (w[0] < 0.0) != (w[1] < 0.0))
        .count();
    crossings as f64 / 2.0 / (left.len() as f64 / rate)
}

#[test]
fn boot_chime_plays_its_second_note() {
    let rate = 48_000;
    let mut gb = GameBoy::new(rate);
    gb.insert(cartridge(false), &BootRom::builtin()).unwrap();
    let mut audio = Vec::new();
    while gb.machine.booting() {
        gb.run_frame();
        gb.drain_audio(&mut audio);
    }
    // The second note sounds for the last 40 frames of the boot; take the start of it.
    let frame = rate as f64 / crate::FRAME_RATE;
    let start = audio.len() - (38.0 * frame) as usize * 2;
    let end = start + (12.0 * frame) as usize * 2;
    let expected = 131_072.0 / (2048.0 - 0x7AC as f64);
    let measured = pitch(&audio[start..end], rate as f64);
    assert!(
        (measured / expected - 1.0).abs() < 0.02,
        "measured {measured:.1} Hz, expected {expected:.1} Hz"
    );
}

/// A stand-in for a CGB's boot ROM, in a dump that keeps the gap: it starts BG palette 0's
/// first colour, picks the mode by the cartridge's CGB flag, ends the colour and hands over.
fn stand_in() -> Vec<u8> {
    let mut rom = vec![0; 0x900];
    rom[..11].copy_from_slice(&[
        0x3E, 0x80, 0xE0, 0x68, // LD A,$80 / LDH (BCPS),A
        0x3E, 0x1F, 0xE0, 0x69, // LD A,$1F / LDH (BCPD),A
        0xC3, 0x00, 0x02, // JP $0200
    ]);
    rom[0xFE..0x100].copy_from_slice(&[0xE0, 0x50]); // LDH (BANK),A
    rom[0x100..0x200].fill(0x77);
    rom[0x200..0x214].copy_from_slice(&[
        0xFA, 0x43, 0x01, // LD A,($0143)
        0xCB, 0x7F, // BIT 7,A
        0x20, 0x02, // JR NZ,+2
        0x3E, 0x04, // LD A,$04
        0xE0, 0x4C, // LDH (KEY0),A
        0x3E, 0x7C, // LD A,$7C
        0xE0, 0x69, // LDH (BCPD),A
        0x3E, 0x11, // LD A,$11
        0xC3, 0xFE, 0x00, // JP $00FE
    ]);
    rom[0x8FF] = 0xA5;
    rom
}

fn cartridge_flagged(flag: u8) -> Cartridge {
    let mut rom = cartridge(false).rom().to_vec();
    rom[0x143] = flag;
    rom[0x14D] = header_checksum(&rom);
    Cartridge::new(rom).unwrap()
}

fn handed_over(flag: u8) -> GameBoy {
    let mut gb = GameBoy::new(48_000);
    let boot_rom = BootRom::new(&stand_in()).unwrap();
    gb.insert(cartridge_flagged(flag), &boot_rom).unwrap();
    while gb.machine.booting() || gb.cpu.regs.pc != 0x0100 {
        assert!(gb.machine.dots < 1000, "the boot ROM did not hand over");
        gb.cpu.step(&mut gb.machine);
    }
    gb
}

#[test]
fn a_color_boot_rom_lies_around_the_cartridge_s_header() {
    let cart = cartridge_flagged(0x00);
    let rom = cart.rom().to_vec();
    let mut gb = GameBoy::new(48_000);
    let boot_rom = BootRom::new(&stand_in()).unwrap();
    gb.insert(cart, &boot_rom).unwrap();
    let m = &gb.machine;
    let covered = [0x0000, 0x00FF, 0x0200, 0x08FF].map(|addr| m.load(addr));
    assert_eq!(covered, [0x3E, 0x50, 0xFA, 0xA5]);
    for addr in [0x0100, 0x0104, 0x01FF, 0x0900] {
        assert_eq!(m.load(addr), rom[addr as usize], "{addr:#06x}");
    }
    let gb = handed_over(0x00);
    for addr in [0x0000, 0x00FF, 0x0200, 0x08FF] {
        assert_eq!(gb.machine.load(addr), rom[addr as usize], "{addr:#06x}");
    }
}

#[test]
fn a_color_boot_rom_dump_may_leave_the_gap_out() {
    let whole = stand_in();
    let packed = [&whole[..0x100], &whole[0x200..]].concat();
    let mut gb = GameBoy::new(48_000);
    let boot_rom = BootRom::new(&packed).unwrap();
    gb.insert(cartridge_flagged(0x00), &boot_rom).unwrap();
    assert_eq!(gb.machine.load(0x0200), 0xFA);
    assert_eq!(gb.machine.load(0x08FF), 0xA5);
    assert_eq!(BootRom::new(&whole[..0x100]).unwrap().model(), crate::Model::Dmg);
    assert!(BootRom::new(&whole[..0x101]).is_none());
    assert!(BootRom::new(&[whole, vec![0]].concat()).is_none());
}

#[test]
fn key0_s_bit_2_picks_compatibility() {
    use crate::cpu::Bus;
    let mut gb = GameBoy::new(48_000);
    let boot_rom = BootRom::new(&stand_in()).unwrap();
    gb.insert(cartridge_flagged(0x00), &boot_rom).unwrap();
    for (value, compatible) in [(0x04, true), (0x00, false)] {
        gb.machine.write(0xFF4C, value);
        assert_eq!(gb.machine.ppu.compatible, compatible, "{value:#04x}");
    }
}

#[test]
fn a_color_boot_rom_picks_compatibility_and_its_palettes_stay() {
    use crate::cpu::Bus;
    let mut gb = handed_over(0x00);
    assert!(gb.machine.ppu.compatible);
    // The colour's second byte was written after KEY0; the registers lock with the hand-over.
    let colour = [0, 1].map(|index| {
        gb.machine.ppu.write_palette(0xFF68, index);
        gb.machine.ppu.read_palette(0xFF69)
    });
    assert_eq!(colour, [0x1F, 0x7C]);
    assert_eq!(gb.machine.load(0xFF69), 0xFF);
    gb.machine.write(0xFF4C, 0x80);
    assert!(gb.machine.ppu.compatible);
}

#[test]
fn a_color_boot_rom_leaves_a_colour_cartridge_the_cgb_s_registers() {
    use crate::cpu::Bus;
    let mut gb = handed_over(0x80);
    assert!(!gb.machine.ppu.compatible);
    assert_eq!(gb.machine.load(0xFF68), 0xC2);
    gb.machine.write(0xFF4C, 0x04);
    assert!(!gb.machine.ppu.compatible);
}

// A skipped boot's cartridge running `code` from 0x100, past the header.
fn skipped_running(code: &[u8]) -> GameBoy {
    let mut rom = cartridge(false).rom().to_vec();
    rom[0x100..0x100 + code.len()].copy_from_slice(code);
    let mut gb = GameBoy::new(48_000);
    gb.insert(Cartridge::new(rom).unwrap(), crate::Model::Dmg).unwrap();
    gb
}

fn blank(gb: &GameBoy) -> bool {
    gb.frame().chunks(4).all(|pixel| pixel == &gb.frame()[..4])
}

#[test]
fn a_skipped_boot_hides_the_logo_it_left_until_the_lcd_first_goes_off() {
    // jr -2: the LCD stays on with the logo.
    let mut gb = skipped_running(&[0x18, 0xFE]);
    for _ in 0..180 {
        gb.run_frame();
        assert!(blank(&gb), "hidden while the game has not turned the LCD off");
    }
    gb.run_frame();
    assert!(!blank(&gb), "three seconds on, the logo shows");
    // ld a, 0; ldh (0x40), a; ld a, 0x91; ldh (0x40), a; jr -2
    let mut gb = skipped_running(&[0x3E, 0x00, 0xE0, 0x40, 0x3E, 0x91, 0xE0, 0x40, 0x18, 0xFE]);
    for _ in 0..5 {
        gb.run_frame();
    }
    assert!(!blank(&gb), "shown once the game turned the LCD off and on");
}

#[test]
fn a_dmg_boot_rom_s_logo_is_hidden_once_it_hands_over() {
    use crate::cpu::Bus;
    let mut gb = booted(false);
    assert!(gb.machine.hidden_frames > 0, "hidden from the hand-over");
    gb.machine.write(0xFF40, 0x00);
    assert_eq!(gb.machine.hidden_frames, 0, "shown from the LCD's first turning off");
}
