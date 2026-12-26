use crate::state::FORMAT;
use crate::{BootRom, Cartridge, GameBoy, Model, StateError};

fn cartridge(title: u8, kind: u8, ram: u8) -> Cartridge {
    let mut rom = vec![0; 0x8000];
    rom[0x134] = title;
    rom[0x147] = kind;
    rom[0x149] = ram;
    rom[0x14D] = rom[0x134..0x14D]
        .iter()
        .fold(0u8, |x, &b| x.wrapping_sub(b).wrapping_sub(1));
    // From $0150: enable RAM, then write A to its first byte and count A up for ever.
    rom[0x100..0x103].copy_from_slice(&[0xC3, 0x50, 0x01]);
    rom[0x150..0x15E].copy_from_slice(&[
        0x3E, 0x0A, 0xEA, 0x00, 0x00, 0xEA, 0x00, 0xA0, 0x3C, 0xC3, 0x55, 0x01, 0x00, 0x00,
    ]);
    Cartridge::new(rom).unwrap()
}

fn running(model: Model) -> GameBoy {
    let mut gb = GameBoy::new(48_000);
    gb.insert(cartridge(1, 0x03, 2), model).unwrap();
    for _ in 0..3 {
        gb.run_frame();
    }
    gb
}

fn state_of(gb: &GameBoy) -> Vec<u8> {
    let mut state = Vec::new();
    gb.save_state(&mut state).unwrap();
    state
}

// Recomputes the trailing checksum, so a change reaches the check it is meant for.
fn resealed(mut state: Vec<u8>) -> Vec<u8> {
    state.truncate(state.len() - 8);
    state.extend(crate::state::fingerprint(&state).to_le_bytes());
    state
}

#[test]
fn a_loaded_state_carries_on_as_the_saved_game_does() {
    let mut saved = running(Model::Cgb);
    let state = state_of(&saved);
    let mut loaded = GameBoy::new(48_000);
    loaded.insert(cartridge(1, 0x03, 2), Model::Cgb).unwrap();
    loaded.load_state(&state).unwrap();
    for _ in 0..5 {
        saved.run_frame();
        loaded.run_frame();
    }
    assert_eq!(state_of(&saved), state_of(&loaded));
    assert_eq!(saved.frame(), loaded.frame());
}

#[test]
fn a_state_brings_its_model() {
    let state = state_of(&running(Model::Cgb));
    let mut gb = running(Model::Dmg);
    gb.load_state(&state).unwrap();
    assert_eq!(gb.model(), Model::Cgb);
    assert_eq!(state_of(&gb), state);
}

#[test]
fn a_load_counts_as_a_change_to_the_battery_ram_only_if_it_differs() {
    let state = state_of(&running(Model::Dmg));
    let mut same = running(Model::Dmg);
    let before = same.save_generation();
    same.load_state(&state).unwrap();
    assert_eq!(same.save_generation(), before);

    let mut later = running(Model::Dmg);
    later.run_frame();
    let before = later.save_generation();
    later.load_state(&state).unwrap();
    assert!(later.save_generation() > before);
    assert_eq!(later.battery_ram(), running(Model::Dmg).battery_ram());
}

#[test]
fn a_state_refused_leaves_the_game_as_it_was() {
    let state = state_of(&running(Model::Dmg));
    let mut gb = running(Model::Cgb);
    let before = state_of(&gb);
    let refuse = |gb: &mut GameBoy, bytes: &[u8], error| {
        assert_eq!(gb.load_state(bytes), Err(error));
        assert_eq!(state_of(gb), before);
    };
    refuse(&mut gb, b"not a state at all", StateError::NotAState);
    refuse(&mut gb, &state[..state.len() - 1], StateError::Corrupt);
    let mut flipped = state.clone();
    flipped[state.len() / 2] ^= 1;
    refuse(&mut gb, &flipped, StateError::Corrupt);
    // MAGIC, FORMAT, the model, the game and the layout's length lead the layout.
    for (at, value) in [(8, 2), (10, 2), (23, b'?')] {
        let mut other = state.clone();
        other[at] = value;
        refuse(&mut gb, &resealed(other), StateError::Incompatible);
    }
    let mut longer = state.clone();
    longer.insert(state.len() - 8, 0);
    refuse(&mut gb, &resealed(longer), StateError::Corrupt);
    let mut other = GameBoy::new(48_000);
    other.insert(cartridge(2, 0x03, 2), Model::Dmg).unwrap();
    refuse(&mut gb, &state_of(&other), StateError::OtherGame);
}

#[test]
fn no_state_is_taken_without_a_game_past_its_boot_rom() {
    let mut out = Vec::new();
    assert_eq!(
        GameBoy::new(48_000).save_state(&mut out),
        Err(StateError::NotRunning)
    );
    let mut gb = GameBoy::new(48_000);
    gb.insert(cartridge(1, 0x03, 2), &BootRom::builtin()).unwrap();
    gb.run_frame();
    assert!(gb.booting());
    assert_eq!(gb.save_state(&mut out), Err(StateError::NotRunning));
    assert_eq!(
        GameBoy::new(48_000).load_state(&state_of(&running(Model::Dmg))),
        Err(StateError::NotRunning)
    );
}

#[test]
fn a_damaged_state_that_passes_its_checksum_neither_panics_nor_hangs() {
    for model in [Model::Dmg, Model::Cgb] {
        let state = state_of(&running(model));
        for at in (0..state.len() - 8).step_by(1999) {
            for value in [0xFF, 0x05] {
                let mut damaged = state.clone();
                damaged[at] = value;
                let mut gb = running(model);
                if gb.load_state(&resealed(damaged)).is_ok() {
                    gb.run_frame();
                }
            }
        }
    }
}

#[test]
fn a_state_taken_right_after_a_speed_switch_loads() {
    let mut rom = vec![0; 0x8000];
    rom[0x143] = 0x80;
    rom[0x14D] = rom[0x134..0x14D]
        .iter()
        .fold(0u8, |x, &b| x.wrapping_sub(b).wrapping_sub(1));
    rom[0x100..0x103].copy_from_slice(&[0xC3, 0x50, 0x01]);
    // Into double speed and back: each STOP stalls in a single instruction.
    rom[0x150..0x15E].copy_from_slice(&[
        0x3E, 0x01, 0xE0, 0x4D, 0x10, 0x00, 0x3E, 0x01, 0xE0, 0x4D, 0x10, 0x00, 0x18, 0xFE,
    ]);
    let cartridge = Cartridge::new(rom).unwrap();
    let mut gb = GameBoy::new(48_000);
    gb.insert(cartridge.clone(), Model::Cgb).unwrap();
    gb.run_frame();
    assert!(gb.dot_debt < -(crate::CYCLES_PER_FRAME as i64));
    let mut loaded = GameBoy::new(48_000);
    loaded.insert(cartridge, Model::Cgb).unwrap();
    loaded.load_state(&state_of(&gb)).unwrap();
}

// States as earlier layouts wrote them, of `running`'s game; `cartridge` must keep building
// the same ROM. Each released layout adds its pair and none is ever replaced.
const KEPT: [&[u8]; 2] = [
    include_bytes!("../fixtures/state-1-dmg.state"),
    include_bytes!("../fixtures/state-1-cgb.state"),
];

#[test]
fn states_of_earlier_layouts_still_load_and_run() {
    for kept in KEPT {
        let mut gb = running(Model::Dmg);
        gb.load_state(kept).unwrap();
        assert_eq!(gb.machine.hidden_frames, 0, "a state from before the count shows at once");
        let now = state_of(&gb);
        let layout = |state| FORMAT.open(state, true).unwrap().layout();
        if layout(kept) == layout(&now) {
            assert_eq!(now, kept);
        }
        for _ in 0..5 {
            gb.run_frame();
        }
    }
}

// INTACT_STATE_FIXTURE=<n> writes the pair for a layout about to be released.
#[test]
#[ignore = "writes fixtures"]
fn zz_write_state_fixtures() {
    let n = std::env::var("INTACT_STATE_FIXTURE").expect("INTACT_STATE_FIXTURE=<n>");
    for (model, name) in [(Model::Dmg, "dmg"), (Model::Cgb, "cgb")] {
        let path = format!(
            "{}/fixtures/state-{n}-{name}.state",
            env!("CARGO_MANIFEST_DIR")
        );
        let kept = std::fs::metadata(&path).is_ok_and(|file| file.len() > 0);
        assert!(!kept, "{path} is kept as it is");
        std::fs::write(path, state_of(&running(model))).unwrap();
    }
}

#[test]
fn a_state_with_a_field_the_core_dropped_and_one_it_lacks_loads() {
    let state = state_of(&running(Model::Cgb));
    // To this core, `tim0` is a field it no longer has, and `tima` one the state lacks.
    let at = state.windows(5).position(|w| w == b"tima:").unwrap();
    let mut renamed = state.clone();
    renamed[at..at + 4].copy_from_slice(b"tim0");
    let mut gb = running(Model::Dmg);
    gb.load_state(&resealed(renamed)).unwrap();
    let mut whole = running(Model::Dmg);
    whole.load_state(&state).unwrap();
    let differing = state_of(&gb)
        .iter()
        .zip(&state_of(&whole))
        .filter(|(a, b)| a != b)
        .count();
    assert!(differing <= 1, "{differing} bytes differ");
    gb.run_frame();
}

#[test]
fn a_snapshot_is_the_state_without_its_seal_and_only_loads_as_one() {
    let mut gb = running(Model::Cgb);
    let state = state_of(&gb);
    let mut snapshot = Vec::new();
    gb.save_snapshot(&mut snapshot).unwrap();
    let body = state.len() - 8;
    assert!(snapshot[..body] == state[..body] && snapshot[body..] == [0; 8]);
    assert_eq!(gb.load_state(&snapshot), Err(StateError::Corrupt));
    for _ in 0..3 {
        gb.run_frame();
    }
    gb.load_snapshot(&snapshot).unwrap();
    assert!(state_of(&gb) == state);
}
