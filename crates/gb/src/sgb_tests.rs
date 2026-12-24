use crate::sgb::{BORDER_HEIGHT, BORDER_WIDTH, SCREEN_X, SCREEN_Y};
use crate::{rgba555, Cartridge, GameBoy, Model, Palette, HEIGHT, WIDTH};

fn cartridge(sgb: bool) -> Cartridge {
    let mut rom = sm83_asm::assemble(include_str!("sgb-test.asm")).unwrap();
    rom.resize(0x8000, 0);
    if sgb {
        rom[0x146] = 0x03;
        rom[0x14B] = 0x33;
    }
    rom[0x14D] = rom[0x134..0x14D]
        .iter()
        .fold(0u8, |x, &b| x.wrapping_sub(b).wrapping_sub(1));
    Cartridge::new(rom).unwrap()
}

fn run(gb: &mut GameBoy) {
    for _ in 0..30 {
        gb.run_frame();
    }
    assert_eq!(gb.machine.load(0xC100), 1);
}

fn pixel(gb: &GameBoy, x: usize, y: usize) -> [u8; 4] {
    let (width, _) = gb.frame_size();
    let i = (y * width + x) * 4;
    gb.frame()[i..i + 4].try_into().unwrap()
}

#[test]
fn a_game_on_a_super_game_boy_finds_two_joypads_and_colours_by_tile() {
    let mut gb = GameBoy::new(48_000);
    gb.insert(cartridge(true), Model::Sgb).unwrap();
    assert_eq!(gb.cpu.regs.c, 0x14);
    run(&mut gb);
    let ids = [gb.machine.load(0xC000) & 0x0F, gb.machine.load(0xC001) & 0x0F];
    assert_ne!(ids[0], ids[1]);
    assert!(ids.iter().all(|id| matches!(id, 0x0E | 0x0F)), "{ids:?}");
    // Shade 3 in palette 0, and in palette 1 on the block's tiles.
    assert_eq!(pixel(&gb, 0, 0), rgba555(0x7FFF));
    assert_eq!(pixel(&gb, 3 * 8, 4 * 8), rgba555(0x7C00));
    assert_eq!(pixel(&gb, 2 * 8, 3 * 8), rgba555(0x7C00));
    assert_eq!(pixel(&gb, 6 * 8, 4 * 8), rgba555(0x7FFF));
    // In the palette's shades instead, at once, though the picture is masked: shade 3 is the
    // darkest.
    gb.machine.sgb.as_mut().unwrap().mask = 1;
    gb.set_sgb_colors(false);
    assert_eq!(pixel(&gb, 3 * 8, 4 * 8), Palette::GREEN.rgba(3));
    gb.set_sgb_colors(true);
    assert_eq!(pixel(&gb, 3 * 8, 4 * 8), rgba555(0x7C00));
    gb.machine.sgb.as_mut().unwrap().mask = 0;
    // The SNES screen round it when asked for; no border sent, so black.
    assert_eq!(gb.frame_size(), (WIDTH, HEIGHT));
    gb.set_sgb_border(true);
    assert_eq!(gb.frame_size(), (BORDER_WIDTH, BORDER_HEIGHT));
    assert_eq!(pixel(&gb, SCREEN_X + 3 * 8, SCREEN_Y + 4 * 8), rgba555(0x7C00));
    assert_eq!(pixel(&gb, 0, 0), [0, 0, 0, 0xFF]);
}

#[test]
fn a_game_without_sgb_support_gets_the_default_palette_and_one_joypad() {
    let mut gb = GameBoy::new(48_000);
    gb.insert(cartridge(false), Model::Sgb).unwrap();
    run(&mut gb);
    assert_eq!(gb.machine.load(0xC000) & 0x0F, 0x0F);
    assert_eq!(gb.machine.load(0xC001) & 0x0F, 0x0F);
    let darkest = rgba555(0x30 >> 3 | (0x18 >> 3) << 5 | (0x50 >> 3) << 10);
    assert_eq!(pixel(&gb, 3 * 8, 4 * 8), darkest);
}

#[test]
fn a_super_game_boy_state_loads_back_with_its_colours() {
    let mut gb = GameBoy::new(48_000);
    gb.insert(cartridge(true), Model::Sgb).unwrap();
    run(&mut gb);
    let mut state = Vec::new();
    gb.save_state(&mut state).unwrap();
    let frame = gb.frame().to_vec();
    let mut other = GameBoy::new(48_000);
    other.insert(cartridge(true), Model::Sgb).unwrap();
    other.load_state(&state).unwrap();
    other.run_frame();
    assert_eq!(other.frame(), &frame[..]);
    // On a Game Boy the same state runs without the Super Game Boy.
    let mut plain = GameBoy::new(48_000);
    plain.insert(cartridge(true), Model::Dmg).unwrap();
    plain.load_state(&state).unwrap();
    assert_ne!(plain.model(), Model::Sgb);
}

#[test]
fn a_game_boy_state_on_a_super_game_boy_keeps_it_one() {
    let mut gb = GameBoy::new(48_000);
    gb.insert(cartridge(true), Model::Dmg).unwrap();
    run(&mut gb);
    let mut state = Vec::new();
    gb.save_state(&mut state).unwrap();
    let mut other = GameBoy::new(48_000);
    other.insert(cartridge(true), Model::Sgb).unwrap();
    other.load_state(&state).unwrap();
    assert_eq!(other.model(), Model::Sgb);
}

#[test]
fn the_same_game_on_a_game_boy_stays_as_it_was() {
    let mut gb = GameBoy::new(48_000);
    gb.insert(cartridge(true), Model::Dmg).unwrap();
    run(&mut gb);
    assert_ne!(gb.model(), Model::Sgb);
    assert_eq!(gb.machine.load(0xC000) & 0x0F, 0x0F);
}

#[test]
fn a_color_state_on_a_super_game_boy_runs_as_a_color() {
    let mut rom = sm83_asm::assemble(include_str!("sgb-test.asm")).unwrap();
    rom.resize(0x8000, 0);
    rom[0x143] = 0x80;
    rom[0x146] = 0x03;
    rom[0x14B] = 0x33;
    rom[0x14D] = rom[0x134..0x14D].iter().fold(0u8, |x, &b| x.wrapping_sub(b).wrapping_sub(1));
    let cartridge = Cartridge::new(rom).unwrap();
    let mut gb = GameBoy::new(48_000);
    gb.insert(cartridge.clone(), Model::Cgb).unwrap();
    run(&mut gb);
    let mut state = Vec::new();
    gb.save_state(&mut state).unwrap();
    let frame = gb.frame().to_vec();
    let mut other = GameBoy::new(48_000);
    other.insert_super(cartridge).unwrap();
    other.load_state(&state).unwrap();
    assert_ne!(other.model(), Model::Sgb);
    assert_eq!(other.model(), Model::Cgb);
    assert_eq!(other.frame(), &frame[..]);
}

#[test]
fn a_super_game_boy_state_on_a_color_runs_on_the_super_game_boy() {
    let mut rom = sm83_asm::assemble(include_str!("sgb-test.asm")).unwrap();
    rom.resize(0x8000, 0);
    rom[0x143] = 0x80;
    rom[0x146] = 0x03;
    rom[0x14B] = 0x33;
    rom[0x14D] = rom[0x134..0x14D].iter().fold(0u8, |x, &b| x.wrapping_sub(b).wrapping_sub(1));
    let cartridge = Cartridge::new(rom).unwrap();
    let mut gb = GameBoy::new(48_000);
    gb.insert(cartridge.clone(), Model::Sgb).unwrap();
    run(&mut gb);
    let mut state = Vec::new();
    gb.save_state(&mut state).unwrap();
    let frame = gb.frame().to_vec();
    let mut other = GameBoy::new(48_000);
    other.insert(cartridge, Model::Cgb).unwrap();
    other.load_state(&state).unwrap();
    assert_eq!(other.model(), Model::Sgb);
    assert_eq!(other.frame(), &frame[..]);
}

#[test]
fn what_the_boot_left_stays_hidden_until_the_game_turns_the_lcd_off() {
    let mut gb = GameBoy::new(48_000);
    gb.insert(cartridge(true), Model::Sgb).unwrap();
    assert!(!gb.machine.sgb.as_ref().unwrap().shown);
    run(&mut gb);
    assert!(gb.machine.sgb.as_ref().unwrap().shown);
}

#[test]
fn a_super_game_boy_state_of_a_game_boy_game_on_a_color_drops_the_super_game_boy() {
    let mut gb = GameBoy::new(48_000);
    gb.insert(cartridge(true), Model::Sgb).unwrap();
    run(&mut gb);
    let mut state = Vec::new();
    gb.save_state(&mut state).unwrap();
    // The Color's colours chosen for a Game Boy game, as with a Color's boot dump.
    let mut other = GameBoy::new(48_000);
    other.insert(cartridge(true), Model::Cgb).unwrap();
    other.load_state(&state).unwrap();
    assert_ne!(other.model(), Model::Sgb);
}

#[test]
fn the_picture_kept_while_hidden_is_dropped_when_the_lcd_goes_off() {
    use crate::cpu::Bus;
    let mut gb = GameBoy::new(48_000);
    gb.insert(cartridge(true), Model::Sgb).unwrap();
    gb.machine.sgb.as_mut().unwrap().picture.fill(3);
    gb.machine.write(0xFF40, 0x00);
    let sgb = gb.machine.sgb.as_ref().unwrap();
    assert!(sgb.shown);
    assert!(sgb.picture.iter().all(|&value| value == 0), "the torn logo isn't kept");
}

#[test]
fn a_cartridge_put_in_has_a_picture_of_its_own_size_before_it_runs() {
    let fits = |gb: &GameBoy| {
        let (width, height) = gb.frame_size();
        assert_eq!(gb.frame().len(), width * height * 4);
    };
    let mut gb = GameBoy::new(48_000);
    gb.set_sgb_border(true);
    gb.insert(cartridge(true), Model::Sgb).unwrap();
    assert_eq!(gb.frame_size(), (BORDER_WIDTH, BORDER_HEIGHT));
    fits(&gb);
    gb.run_frame();
    gb.insert(cartridge(true), Model::Dmg).unwrap();
    assert_eq!(gb.frame_size(), (WIDTH, HEIGHT));
    fits(&gb);
}

#[test]
fn a_state_with_a_super_game_boy_that_cannot_be_is_corrupt() {
    let spoils: [fn(&mut crate::sgb::Sgb); 3] = [
        |sgb| sgb.attributes[7] = 4,
        |sgb| sgb.players = 3,
        |sgb| sgb.player = 1,
    ];
    for spoil in spoils {
        let mut gb = GameBoy::new(48_000);
        gb.insert(cartridge(true), Model::Sgb).unwrap();
        let mut good = Vec::new();
        gb.save_state(&mut good).unwrap();
        spoil(gb.machine.sgb.as_deref_mut().unwrap());
        let mut state = Vec::new();
        gb.save_state(&mut state).unwrap();
        gb.load_state(&good).unwrap();
        assert_eq!(gb.load_state(&state), Err(crate::StateError::Corrupt));
    }
}
