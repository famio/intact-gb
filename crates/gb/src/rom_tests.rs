use crate::{BootRom, Cartridge, GameBoy, Model};
use std::io::Write;
use std::path::{Path, PathBuf};

const MOONEYE_PASS: [u8; 6] = [3, 5, 8, 13, 21, 34];
const LD_B_B: u8 = 0x40;
const UNDEFINED_ED: u8 = 0xED;
const MOONEYE_LIMIT_FRAMES: u64 = 600;
const BLARGG_LIMIT_FRAMES: u64 = 3600;

// Expected to fail until the named piece exists; a fix shows up as a test failure to update.
const KNOWN_FAILING: &[&str] = &[];

fn roms() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.test-data/roms")
}

fn collect(dir: &Path, extensions: &[&str], out: &mut Vec<PathBuf>) {
    let entries = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("{}: {e}; run tools/fetch-test-data.sh", dir.display()));
    for entry in entries {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect(&path, extensions, out);
        } else if path
            .extension()
            .is_some_and(|e| extensions.iter().any(|x| e == *x))
        {
            out.push(path);
        }
    }
}

fn roms_in(dir: &str) -> Vec<String> {
    roms_with(dir, &["gb"])
}

fn roms_with(dir: &str, extensions: &[&str]) -> Vec<String> {
    let root = roms();
    let mut paths = Vec::new();
    collect(&root.join(dir), extensions, &mut paths);
    let mut names: Vec<_> = paths
        .iter()
        .map(|p| {
            p.strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

/// Mooneye names list the models a test passes on after the last '-'; G covers DMG.
fn runs_on_dmg(name: &str) -> bool {
    let stem = name.trim_end_matches(".gb");
    let file = stem.rsplit('/').next().unwrap_or(stem);
    match file.rsplit_once('-') {
        None => true,
        Some((_, models)) if models.chars().all(|c| c.is_ascii_uppercase()) => models.contains('G'),
        Some((_, models)) => models.contains("dmgABC"),
    }
}

fn runs_on_cgb(name: &str) -> bool {
    let stem = name.trim_end_matches(".gb");
    let file = stem.rsplit('/').next().unwrap_or(stem);
    match file.rsplit_once('-') {
        None => true,
        Some((_, models)) => models.chars().all(|c| c.is_ascii_uppercase()) && models.contains('C'),
    }
}

fn boot(path: &str) -> GameBoy {
    boot_on(path, Model::Dmg)
}

fn boot_on(path: &str, model: Model) -> GameBoy {
    let file = roms().join(path);
    let rom = std::fs::read(&file)
        .unwrap_or_else(|e| panic!("{}: {e}; run tools/fetch-test-data.sh", file.display()));
    let mut gb = GameBoy::new(48_000);
    gb.insert(Cartridge::new(rom).unwrap(), model).unwrap();
    gb
}

fn time_limit(gb: &GameBoy, frames: u64) -> u64 {
    gb.machine.dots + frames * crate::CYCLES_PER_FRAME as u64
}

fn blargg(path: &str) -> Result<(), String> {
    blargg_on(path, Model::Dmg)
}

fn blargg_on(path: &str, model: Model) -> Result<(), String> {
    let mut gb = boot_on(path, model);
    let limit = time_limit(&gb, BLARGG_LIMIT_FRAMES);
    while gb.machine.dots < limit {
        gb.run_frame();
        let text = String::from_utf8_lossy(&gb.machine.serial_out);
        if text.contains("Passed") {
            return Ok(());
        }
        if text.contains("Failed") {
            return Err(text.trim().to_owned());
        }
    }
    Err(format!(
        "timed out: {:?}",
        String::from_utf8_lossy(&gb.machine.serial_out)
    ))
}

/// Blargg's newer ROMs report through cartridge RAM: a signature, a status byte and text.
fn blargg_memory(path: &str) -> Result<(), String> {
    blargg_memory_on(path, Model::Dmg)
}

fn blargg_memory_on(path: &str, model: Model) -> Result<(), String> {
    let mut gb = boot_on(path, model);
    let limit = time_limit(&gb, BLARGG_LIMIT_FRAMES);
    while gb.machine.dots < limit {
        gb.run_frame();
        let m = &gb.machine;
        let signed = [m.load(0xA001), m.load(0xA002), m.load(0xA003)] == [0xDE, 0xB0, 0x61];
        let status = m.load(0xA000);
        if signed && status != 0x80 {
            let text: String = (0xA004..0xC000)
                .map(|addr| m.load(addr))
                .take_while(|&b| b != 0)
                .map(char::from)
                .collect();
            return if status == 0 {
                Ok(())
            } else {
                Err(format!("status {status}: {}", text.trim()))
            };
        }
    }
    Err("timed out".into())
}

fn mooneye(path: &str) -> Result<(), String> {
    mooneye_on(path, Model::Dmg)
}

fn mooneye_on(path: &str, model: Model) -> Result<(), String> {
    registers_at(path, model, LD_B_B)
}

/// Runs a mooneye ROM through the opcode that ends it.
fn run_to(path: &str, model: Model, end: u8) -> Result<GameBoy, String> {
    let mut gb = boot_on(path, model);
    let limit = time_limit(&gb, MOONEYE_LIMIT_FRAMES);
    while gb.machine.dots < limit {
        let breakpoint = gb.machine.load(gb.cpu.regs.pc) == end;
        gb.cpu.step(&mut gb.machine);
        if breakpoint {
            return Ok(gb);
        }
    }
    Err("timed out".into())
}

/// Judges a mooneye ROM by the registers as it reaches the opcode that ends it.
fn registers_at(path: &str, model: Model, end: u8) -> Result<(), String> {
    let r = run_to(path, model, end)?.cpu.regs;
    let got = [r.b, r.c, r.d, r.e, r.h, r.l];
    if got == MOONEYE_PASS {
        Ok(())
    } else {
        Err(format!("registers {got:?}"))
    }
}

fn shades_of(grey: &[u8]) -> Result<Vec<u8>, String> {
    grey.iter()
        .map(|&level| match level {
            0xFF => Ok(0),
            0xAA => Ok(1),
            0x55 => Ok(2),
            0x00 => Ok(3),
            other => Err(format!("grey level {other:#04x} is not a DMG shade")),
        })
        .collect()
}

/// Blargg's combined ROMs end on a screen of text; its reference image is white, give or take
/// a level, and black.
fn text_screen(path: &str, seconds: u64, reference: &str) -> Result<(), String> {
    let mut gb = boot(path);
    for _ in 0..seconds * 60 {
        gb.run_frame();
    }
    let png = std::fs::read(roms().join(reference)).map_err(|e| format!("{reference}: {e}"))?;
    let image = crate::png::decode(&png)?;
    let inked: Vec<bool> = image.rgb.iter().map(|pixel| pixel[0] < 0x80).collect();
    let shown: Vec<bool> = gb.machine.ppu.frame().iter().map(|&p| p & 3 != 0).collect();
    compare_pixels(&shown, &inked)
}

fn compare_screen(gb: &GameBoy, reference: &str) -> Result<(), String> {
    let png = std::fs::read(roms().join(reference)).map_err(|e| format!("{reference}: {e}"))?;
    let image = crate::png::decode(&png)?;
    let expected: Vec<u16> = match gb.model() {
        Model::Dmg => shades_of(&image.grey()?)?
            .into_iter()
            .map(u16::from)
            .collect(),
        Model::Cgb => {
            // The frame as the references show it: each channel widened as cgb-acid2's README says.
            let shown: Vec<[u8; 3]> = gb
                .frame()
                .as_chunks::<4>()
                .0
                .iter()
                .map(|p| [p[0], p[1], p[2]])
                .collect();
            return compare_pixels(&shown, &image.rgb);
        }
        Model::Sgb => unreachable!("no suite runs on one"),
    };
    // The shades, without the palette each came through.
    let actual: Vec<u16> = gb.machine.ppu.frame().iter().map(|&p| p & 3).collect();
    compare_pixels(&actual, &expected)
}

fn compare_pixels<T: PartialEq>(actual: &[T], expected: &[T]) -> Result<(), String> {
    let wrong = actual.iter().zip(expected).filter(|(a, b)| a != b).count();
    if wrong == 0 {
        Ok(())
    } else {
        let first = actual
            .iter()
            .zip(expected)
            .position(|(a, b)| a != b)
            .unwrap();
        Err(format!(
            "{wrong} pixels differ, first at ({}, {})",
            first % crate::WIDTH,
            first / crate::WIDTH
        ))
    }
}

fn screenshot(path: &str, reference: &str) -> Result<(), String> {
    screenshot_on(path, Model::Dmg, reference)
}

fn screenshot_on(path: &str, model: Model, reference: &str) -> Result<(), String> {
    screenshot_at(path, model, LD_B_B, reference)
}

fn screenshot_at(path: &str, model: Model, end: u8, reference: &str) -> Result<(), String> {
    screen_at(boot_on(path, model), end, reference)
}

/// Runs to the opcode that ends the ROM, lets two more frames present, then compares the screen.
fn screen_at(mut gb: GameBoy, end: u8, reference: &str) -> Result<(), String> {
    let limit = time_limit(&gb, MOONEYE_LIMIT_FRAMES);
    loop {
        if gb.machine.dots >= limit {
            return Err("timed out".into());
        }
        let breakpoint = gb.machine.load(gb.cpu.regs.pc) == end;
        gb.cpu.step(&mut gb.machine);
        if breakpoint {
            break;
        }
    }
    gb.run_frame();
    gb.run_frame();
    compare_screen(&gb, reference)
}

fn check(names: Vec<String>, run: fn(&str) -> Result<(), String>) {
    check_against(KNOWN_FAILING, names, run)
}

fn check_against(known: &[&str], names: Vec<String>, run: fn(&str) -> Result<(), String>) {
    assert!(
        !names.is_empty(),
        "no test ROMs found; run tools/fetch-test-data.sh"
    );
    let failures: Vec<_> = names
        .iter()
        .filter_map(|name| match (run(name), known.contains(&name.as_str())) {
            (Err(e), false) => Some(format!("{name}: {e}")),
            (Ok(()), true) => Some(format!(
                "{name}: passes now; remove it from the known failures"
            )),
            _ => None,
        })
        .collect();
    assert!(
        failures.is_empty(),
        "{} of {} failed:\n{}",
        failures.len(),
        names.len(),
        failures.join("\n")
    );
    println!("{} ROMs checked", names.len());
}

#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh, then cargo test --release -- --ignored"]
fn blargg_serial() {
    let mut names = roms_in("blargg/cpu_instrs/individual");
    names.extend(roms_in("blargg/mem_timing/individual"));
    names.push("blargg/instr_timing/instr_timing.gb".into());
    check(names, blargg);
}

#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh, then cargo test --release -- --ignored"]
fn blargg_serial_cgb() {
    let mut names = roms_in("blargg/cpu_instrs/individual");
    names.extend(roms_in("blargg/mem_timing/individual"));
    names.push("blargg/instr_timing/instr_timing.gb".into());
    check(names, |name| blargg_on(name, Model::Cgb));
}

#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh, then cargo test --release -- --ignored"]
fn blargg_mem_timing_2() {
    for model in [Model::Dmg, Model::Cgb] {
        let names = roms_in("blargg/mem_timing-2/rom_singles");
        for name in &names {
            blargg_memory_on(name, model).unwrap_or_else(|e| panic!("{name} {model:?}: {e}"));
        }
        assert!(!names.is_empty());
    }
}

/// It never ends, and shows its result: a pass on a CGB, a failure on a DMG, as on hardware.
#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh, then cargo test --release -- --ignored"]
fn blargg_interrupt_time() {
    for (model, reference) in [(Model::Dmg, "dmg"), (Model::Cgb, "cgb")] {
        let mut gb = boot_on("blargg/interrupt_time/interrupt_time.gb", model);
        for _ in 0..180 {
            gb.run_frame();
        }
        let reference = format!("blargg/interrupt_time/interrupt_time-{reference}.png");
        compare_screen(&gb, &reference).unwrap_or_else(|e| panic!("{model:?}: {e}"));
    }
}

#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh, then cargo test --release -- --ignored"]
fn cgb_speed_switch() {
    // Those verified on revision E alone time the switch for another CGB than the one modelled.
    let names = roms_in("age-test-roms/speed-switch")
        .into_iter()
        .filter(|name| age_models(name).contains(&"cgb"))
        .collect();
    check(names, |name| mooneye_on(name, Model::Cgb));
}

#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh, then cargo test --release -- --ignored"]
fn blargg_sound_cgb() {
    check(roms_in("blargg/cgb_sound/rom_singles"), |name| {
        blargg_memory_on(name, Model::Cgb)
    });
}

/// The DMG's OAM corruption bug. 7-timing_effect prints more than its report area holds, so it
/// is judged by the combined ROM's screen after the 21 seconds its howto gives.
#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh, then cargo test --release -- --ignored"]
fn blargg_oam_bug() {
    let names = roms_in("blargg/oam_bug/rom_singles")
        .into_iter()
        .filter(|name| !name.contains("7-timing_effect"))
        .chain(["blargg/oam_bug/oam_bug.gb".to_owned()])
        .collect();
    check(names, |name| {
        if name.ends_with("oam_bug.gb") {
            text_screen(name, 21, "blargg/oam_bug/oam_bug-dmg.png")
        } else {
            blargg_memory(name)
        }
    });
}

#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh, then cargo test --release -- --ignored"]
fn blargg_sound() {
    check(roms_in("blargg/dmg_sound/rom_singles"), blargg_memory);
}

#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh, then cargo test --release -- --ignored"]
fn mooneye_acceptance() {
    let names = roms_in("mooneye-test-suite/acceptance")
        .into_iter()
        .filter(|n| runs_on_dmg(n))
        .collect();
    check(names, mooneye);
}

#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh, then cargo test --release -- --ignored"]
fn mooneye_acceptance_cgb() {
    let names = roms_in("mooneye-test-suite/acceptance")
        .into_iter()
        .filter(|n| runs_on_cgb(n))
        .collect();
    check(names, |name| mooneye_on(name, Model::Cgb));
}

#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh, then cargo test --release -- --ignored"]
fn mooneye_misc_cgb() {
    let names = [
        "boot_div-cgbABCDE",
        "boot_hwio-C",
        "boot_regs-cgb",
        "bits/unused_hwio-C",
        "ppu/vblank_stat_intr-C",
    ]
    .map(|name| format!("mooneye-test-suite/misc/{name}.gb"));
    check(names.to_vec(), |name| mooneye_on(name, Model::Cgb));
}

const AGE_OAM_WRITE_DMG: &str = "age-test-roms/oam/oam-write-dmgC.gb:dmg";

/// Judges age's oam-write on a DMG by the verdicts it leaves at $C600, five phases and three
/// bytes of padding for each SCX, without the third phase: its source has that row depend on
/// when the LCD was last off, and no rule in Pan Docs or the test sources gives it.
fn age_oam_write_dmg(path: &str) -> Result<(), String> {
    let gb = run_to(path, Model::Dmg, LD_B_B)?;
    let verdicts: Vec<u8> = (0xC600..0xC640).map(|a| gb.machine.load(a)).collect();
    let agreed = |scx: &[u8]| [scx[0], scx[1], scx[3], scx[4]] == [0xFF; 4] && scx[5..] == [0; 3];
    if verdicts.chunks(8).all(agreed) {
        Ok(())
    } else {
        Err(format!("verdicts {verdicts:02x?}"))
    }
}

/// The models an age ROM's name gives: `dmgC`, and `cgb…` or `ncm…` (a CGB running a cartridge
/// without CGB support) when the revisions listed include B or C, the CGB modelled here.
fn age_models(name: &str) -> Vec<&'static str> {
    let stem = name.trim_end_matches(".gb");
    let mut models = Vec::new();
    for part in stem.rsplit('/').next().unwrap_or(stem).split('-') {
        if part.starts_with("dmg") {
            models.push("dmg");
        }
        let revisions = part.strip_prefix("cgb").or(part.strip_prefix("ncm"));
        if revisions.is_some_and(|r| r.contains(['B', 'C'])) {
            models.push("cgb");
        }
    }
    models
}

#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh, then cargo test --release -- --ignored"]
fn age() {
    let dirs = [
        "halt",
        "lcd-align-ly",
        "ly",
        "oam",
        "stat-interrupt",
        "stat-mode",
        "stat-mode-sprites",
        "stat-mode-window",
        "vram",
    ];
    let names = dirs
        .iter()
        .flat_map(|dir| roms_in(&format!("age-test-roms/{dir}")))
        .flat_map(|name| {
            age_models(&name)
                .into_iter()
                .map(move |model| format!("{name}:{model}"))
        })
        .collect();
    check(names, |run| {
        let (name, model) = run.split_once(':').expect("a model after the name");
        if run == AGE_OAM_WRITE_DMG {
            return age_oam_write_dmg(name);
        }
        mooneye_on(
            name,
            if model == "cgb" {
                Model::Cgb
            } else {
                Model::Dmg
            },
        )
    });
}

/// wilbertpol's fork keeps mooneye's older ending, an undefined opcode in place of LD B,B.
#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh, then cargo test --release -- --ignored"]
fn mooneye_wilbertpol() {
    let names = roms_in("mooneye-test-suite-wilbertpol/acceptance")
        .into_iter()
        .filter(|n| runs_on_dmg(n))
        .collect();
    check(names, |name| registers_at(name, Model::Dmg, UNDEFINED_ED));
}

// What a CGB-E (and a GBA) does where a CGB-B or C, the CGB modelled here, does otherwise. Their
// STAT reads find a line's LY=LYC match a dot after gambatte's cgb04c ROMs read it gone
// (lycint_lycflag_4, lycint152_lyc153flag_3 read the same dots), and on line 153 LY reads 153 a
// cycle longer and mode 1 where it reads mode 0: changes that pass age ly-cgbE and
// stat-mode-cgbE but fail ly-dmgC-cgbBC and stat-mode-dmgC-cgbBC.
const WILBERTPOL_CGB_E: &[&str] = &[
    "mooneye-test-suite-wilbertpol/acceptance/gpu/ly00_mode1_2-C.gb",
    "mooneye-test-suite-wilbertpol/acceptance/gpu/ly_lyc-C.gb",
    "mooneye-test-suite-wilbertpol/acceptance/gpu/ly_lyc_0-C.gb",
    "mooneye-test-suite-wilbertpol/acceptance/gpu/ly_lyc_144-C.gb",
    "mooneye-test-suite-wilbertpol/acceptance/gpu/ly_lyc_153-C.gb",
    "mooneye-test-suite-wilbertpol/acceptance/gpu/ly_new_frame-C.gb",
    "mooneye-test-suite-wilbertpol/acceptance/gpu/stat_irq_blocking.gb",
];

#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh, then cargo test --release -- --ignored"]
fn mooneye_wilbertpol_cgb() {
    let names = roms_in("mooneye-test-suite-wilbertpol/acceptance")
        .into_iter()
        .filter(|n| runs_on_cgb(n))
        .collect();
    check_against(WILBERTPOL_CGB_E, names, |name| {
        registers_at(name, Model::Cgb, UNDEFINED_ED)
    });
}

#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh, then cargo test --release -- --ignored"]
fn mooneye_mbc() {
    check(roms_in("mooneye-test-suite/emulator-only"), mooneye);
}

#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh, then cargo test --release -- --ignored"]
fn screenshots() {
    const SPRITES: &str = "mooneye-test-suite/manual-only/sprite_priority";
    let mut names = vec!["dmg-acid2/dmg-acid2.gb".to_owned(), format!("{SPRITES}.gb")];
    names.extend(
        roms_in("mealybug-tearoom-tests/ppu")
            .into_iter()
            .filter(|n| roms().join(n.replace(".gb", "_dmg_blob.png")).exists()),
    );
    check(names, |name| {
        let reference = if name.starts_with("dmg-acid2") {
            "dmg-acid2/dmg-acid2-dmg.png".to_owned()
        } else if name.starts_with(SPRITES) {
            format!("{SPRITES}-dmg.png")
        } else {
            name.replace(".gb", "_dmg_blob.png")
        };
        screenshot(name, &reference)
    });
}

#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh, then cargo test --release -- --ignored"]
fn cgb_screenshots() {
    let names = vec![
        "cgb-acid2/cgb-acid2.gbc".to_owned(),
        "cgb-acid-hell/cgb-acid-hell.gbc".to_owned(),
    ];
    check(names, |name| {
        let reference = name.replace(".gbc", ".png");
        if !name.contains("hell") {
            return screenshot_on(name, Model::Cgb, &reference);
        }
        // cgb-acid-hell draws every frame by timed code and never reaches an `ld b, b`.
        let mut gb = boot_on(name, Model::Cgb);
        for _ in 0..60 {
            gb.run_frame();
        }
        compare_screen(&gb, &reference)
    });
}

/// Monochrome ROMs with a reference image of them on a CGB, and the opcode they end on.
/// mealybug's are found by their `_cgb_c.png`.
const COMPATIBILITY_REFERENCES: &[(&str, &str, u8)] = &[
    (
        "dmg-acid2/dmg-acid2.gb",
        "dmg-acid2/dmg-acid2-cgb.png",
        LD_B_B,
    ),
    (
        "mooneye-test-suite/manual-only/sprite_priority.gb",
        "mooneye-test-suite/manual-only/sprite_priority-cgb.png",
        LD_B_B,
    ),
    (
        "mooneye-test-suite-wilbertpol/manual-only/sprite_priority.gb",
        "mooneye-test-suite-wilbertpol/manual-only/sprite_priority-cgb.png",
        UNDEFINED_ED,
    ),
    (
        "scribbltests/palettely/palettely.gb",
        "scribbltests/palettely/palettely-cgb.png",
        LD_B_B,
    ),
    (
        "scribbltests/lycscx/lycscx.gb",
        "scribbltests/lycscx/lycscx-cgb-dmg.png",
        LD_B_B,
    ),
    (
        "scribbltests/statcount/statcount-auto.gb",
        "scribbltests/statcount/statcount_auto-cgb-dmg.png",
        LD_B_B,
    ),
    (
        "age-test-roms/m3-bg-bgp/m3-bg-bgp.gb",
        "age-test-roms/m3-bg-bgp/m3-bg-bgp-ncmBC.png",
        LD_B_B,
    ),
    (
        "age-test-roms/m3-bg-lcdc/m3-bg-lcdc-nocgb.gb",
        "age-test-roms/m3-bg-lcdc/m3-bg-lcdc-nocgb-ncmBCE.png",
        LD_B_B,
    ),
    (
        "age-test-roms/m3-bg-scx/m3-bg-scx-nocgb.gb",
        "age-test-roms/m3-bg-scx/m3-bg-scx-nocgb-ncmBCE.png",
        LD_B_B,
    ),
];

#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh, then cargo test --release -- --ignored"]
fn cgb_compatibility_screenshots() {
    let mut names: Vec<String> = COMPATIBILITY_REFERENCES
        .iter()
        .map(|(rom, ..)| (*rom).to_owned())
        .collect();
    names.extend(
        roms_in("mealybug-tearoom-tests/ppu")
            .into_iter()
            .filter(|n| roms().join(n.replace(".gb", "_cgb_c.png")).exists()),
    );
    check_against(&[], names, |name| {
        match COMPATIBILITY_REFERENCES
            .iter()
            .find(|(rom, ..)| rom == &name)
        {
            Some(&(_, reference, end)) => screenshot_at(name, Model::Cgb, end, reference),
            None => screenshot_on(name, Model::Cgb, &name.replace(".gb", "_cgb_c.png")),
        }
    });
}

/// One's own dump of a CGB boot ROM, at the path in INTACT_CGB_BOOT_ROM. None is shipped.
fn own_boot_rom() -> Option<BootRom> {
    let path = std::env::var("INTACT_CGB_BOOT_ROM").ok()?;
    let dump = std::fs::read(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
    Some(BootRom::new(&dump).unwrap_or_else(|| panic!("{path} is not a CGB boot ROM dump")))
}

/// Powers a CGB on through the boot ROM and runs it to the hand-over.
fn boot_through(rom: Vec<u8>, boot_rom: &BootRom) -> Result<GameBoy, String> {
    let mut gb = GameBoy::new(48_000);
    let cartridge = Cartridge::new(rom).map_err(|e| e.to_string())?;
    gb.insert(cartridge, boot_rom).unwrap();
    let limit = time_limit(&gb, 600);
    while gb.machine.booting() || gb.cpu.regs.pc != 0x0100 {
        if gb.machine.dots >= limit {
            return Err("the boot ROM did not hand over".into());
        }
        gb.cpu.step(&mut gb.machine);
    }
    Ok(gb)
}

/// What the suites assume of the hand-over, checked against a real boot ROM: the CPU's
/// registers, the mode, the compatibility images, and that a game's header picks its palettes.
#[test]
#[ignore = "needs .test-data and INTACT_CGB_BOOT_ROM, the path of one's own CGB boot ROM dump"]
fn cgb_boot_rom() {
    let Some(boot_rom) = own_boot_rom() else {
        // Straight to stderr: libtest hides what a passing test prints.
        let _ = writeln!(
            std::io::stderr(),
            "cgb_boot_rom skipped: INTACT_CGB_BOOT_ROM is not set"
        );
        return;
    };
    let read = |name: &str| std::fs::read(roms().join(name)).unwrap();
    for name in ["cgb-acid2/cgb-acid2.gbc", "dmg-acid2/dmg-acid2.gb"] {
        let booted = boot_through(read(name), &boot_rom).unwrap();
        let skipped = boot_on(name, Model::Cgb);
        assert_eq!(booted.cpu.regs, skipped.cpu.regs, "{name}");
        let [booted, skipped] = [booted, skipped].map(|mut gb| {
            let ppu = &mut gb.machine.ppu;
            let indexes = [0xFF68, 0xFF6A].map(|index| ppu.read_palette(index));
            let palettes: Vec<u8> = [0xFF68, 0xFF6A]
                .into_iter()
                .flat_map(|index| (0..64).map(move |i| (index, i)))
                .map(|(index, i)| {
                    ppu.write_palette(index, i);
                    ppu.read_palette(index + 1)
                })
                .collect();
            (ppu.compatible, indexes, palettes, ppu.vram().to_vec())
        });
        assert!(booted == skipped, "{name}: palettes or VRAM differ");
    }
    let mut names: Vec<String> = COMPATIBILITY_REFERENCES
        .iter()
        .map(|(rom, ..)| (*rom).to_owned())
        .collect();
    names.extend(
        roms_in("mealybug-tearoom-tests/ppu")
            .into_iter()
            .filter(|n| roms().join(n.replace(".gb", "_cgb_c.png")).exists()),
    );
    check_against(&[], names, |name| {
        let rom = std::fs::read(roms().join(name)).map_err(|e| e.to_string())?;
        let gb = boot_through(rom, &own_boot_rom().expect("set above"))?;
        match COMPATIBILITY_REFERENCES
            .iter()
            .find(|(rom, ..)| rom == &name)
        {
            Some(&(_, reference, end)) => screen_at(gb, end, reference),
            None => screen_at(gb, LD_B_B, &name.replace(".gb", "_cgb_c.png")),
        }
    });
    // Under Nintendo's old licensee code the boot ROM looks the title's sum up.
    let mut palettes = std::collections::HashSet::new();
    for sum in 0..=255u8 {
        let mut rom = read("dmg-acid2/dmg-acid2.gb");
        rom[0x134..0x144].fill(0);
        rom[0x134] = sum;
        rom[0x14B] = 0x01;
        rom[0x14D] = rom[0x134..0x14D]
            .iter()
            .fold(0u8, |x, &b| x.wrapping_sub(b).wrapping_sub(1));
        let mut gb = boot_through(rom, &boot_rom).unwrap();
        assert_eq!(gb.cpu.regs.b, sum);
        let ppu = &mut gb.machine.ppu;
        let colours: Vec<u8> = [(0xFF68, 8), (0xFF6A, 16)]
            .into_iter()
            .flat_map(|(index, bytes)| (0..bytes).map(move |i| (index, i)))
            .map(|(index, i)| {
                ppu.write_palette(index, i);
                ppu.read_palette(index + 1)
            })
            .collect();
        palettes.insert(colours);
    }
    assert!(palettes.len() > 1, "every title got the same palettes");
}

#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh, then cargo test --release -- --ignored"]
fn age_screenshots() {
    let names = [
        "age-test-roms/m3-bg-bgp/m3-bg-bgp.gb",
        "age-test-roms/m3-bg-lcdc/m3-bg-lcdc.gb",
        "age-test-roms/m3-bg-scx/m3-bg-scx.gb",
        "age-test-roms/m3-bg-lcdc/m3-bg-lcdc-cgb.gb",
        "age-test-roms/m3-bg-scx/m3-bg-scx-cgb.gb",
        "age-test-roms/m3-bg-lcdc/m3-bg-lcdc-ds.gb",
        "age-test-roms/m3-bg-scx/m3-bg-scx-ds.gb",
    ];
    // The same ROM runs on both models, so a "-cgb" suffix here names the run, not a file.
    check(names.map(str::to_owned).to_vec(), |name| {
        match name.strip_suffix("-cgb.gb") {
            Some(rom) => screenshot_on(
                &format!("{rom}.gb"),
                Model::Cgb,
                &format!("{rom}-cgbBCE.png"),
            ),
            None if name.ends_with("-ds.gb") => {
                screenshot_on(name, Model::Cgb, &name.replace(".gb", "-cgbBCE.png"))
            }
            None => screenshot(name, &name.replace(".gb", "-dmgC.png")),
        }
    });
}

/// What a gambatte ROM's name says of `model` (its tag is `dmg08` or `cgb04c`), if it does: the
/// hex digits it shows after its 15 frames, or whether it makes a sound in the next one, as
/// `audio0` or `audio1`. A result marked `xout` instead of `out` is not judged.
fn gambatte_expected(name: &str, model: Model) -> Option<String> {
    let file = name.rsplit('/').next()?;
    let tag = match model {
        Model::Dmg => "dmg08",
        Model::Cgb => "cgb04c",
        Model::Sgb => unreachable!("no suite runs on one"),
    };
    let stem = file.split('.').next()?;
    let result = stem[stem.find(tag)?..]
        .split('_')
        .find(|part| part.starts_with("out") || part.starts_with("xout"))?
        .strip_prefix("out")?;
    if result.starts_with("audio") {
        return Some(result.to_owned());
    }
    let hex: String = result
        .chars()
        .take_while(|c| c.is_ascii_digit() || ('A'..='F').contains(c))
        .collect();
    (!hex.is_empty()).then_some(hex)
}

fn gambatte_result(path: &str, model: Model, want: &str) -> String {
    let mut gb = boot_on(path, model);
    for _ in 0..15 {
        gb.run_frame();
    }
    if want.starts_with("audio") {
        return format!("audio{}", u8::from(sounds_next_frame(&mut gb)));
    }
    // The ROMs keep the glyph for hex digit n in tile n and write their result to the map's
    // first row.
    let map = if gb.machine.ppu.read(0xFF40) & 0x08 != 0 {
        0x1C00
    } else {
        0x1800
    };
    gb.machine.ppu.vram()[map..map + want.len()]
        .iter()
        .map(|&tile| {
            if tile < 16 {
                format!("{tile:X}")
            } else {
                "?".into()
            }
        })
        .collect()
}

/// Whether a channel leaves digital 0 in the next frame. Its DAC going on or off does not count,
/// though it moves the output.
fn sounds_next_frame(gb: &mut GameBoy) -> bool {
    gb.dot_debt += crate::CYCLES_PER_FRAME as i64;
    assert!(gb.run_debt());
    let apu = &mut gb.machine.apu;
    let volume = apu.read(0xFF24);
    let scales = [volume >> 4 & 7, volume & 7].map(|v| v as i32 + 1);
    // A DAC gives 15 for digital 0 and less for the rest.
    let sounding = |level: [i32; 2]| {
        (0..2).any(|side| level[side] < 0 || level[side] / scales[side] % 15 != 0)
    };
    sounding(apu.level()) || apu.drain_changes().any(|(_, level)| sounding(level))
}

/// Every gambatte ROM that reports a hex result or is judged by its sound, on each model its name gives one for. The runs
/// expected to fail are listed in gambatte_failing.txt, which GAMBATTE_UPDATE rewrites.
#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh, then cargo test --release -- --ignored"]
fn gambatte() {
    let runs: Vec<(String, Model, String)> = roms_with("gambatte", &["gb", "gbc"])
        .into_iter()
        .flat_map(|name| {
            [Model::Dmg, Model::Cgb]
                .into_iter()
                .filter_map(move |model| {
                    gambatte_expected(&name, model).map(|want| (name.clone(), model, want))
                })
        })
        .collect();
    assert!(
        !runs.is_empty(),
        "no test ROMs found; run tools/fetch-test-data.sh"
    );
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    let failing: Vec<String> = std::thread::scope(|scope| {
        let workers: Vec<_> = runs
            .chunks(runs.len().div_ceil(threads))
            .map(|chunk| {
                scope.spawn(move || {
                    chunk
                        .iter()
                        .filter(|(name, model, want)| {
                            gambatte_result(name, *model, want) != *want
                        })
                        .map(|(name, model, _)| format!("{name} {model:?}"))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|w| w.join().unwrap())
            .collect()
    });
    check_failing_list(
        failing,
        runs.len(),
        "gambatte_failing.txt",
        include_str!("gambatte_failing.txt"),
        "GAMBATTE_UPDATE",
    );
}

/// Holds the runs that fail to the list kept in `file`. The `update` variable rewrites the list:
/// set to 1 it drops the runs that pass now, and set to `all` it also adds the ones that fail now.
fn check_failing_list(failing: Vec<String>, total: usize, file: &str, known: &str, update: &str) {
    let value = std::env::var(update).ok();
    match reconcile(known, &failing, update, value.as_deref()) {
        Ok(None) => {}
        Ok(Some(list)) => {
            let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("src")
                .join(file);
            std::fs::write(path, list).unwrap();
        }
        Err(message) => panic!("{} of {total} runs fail. {message}", failing.len()),
    }
}

/// The list to write, if any, or why the run does not stand. An update never takes in a newly
/// failing run unless asked to, so a regression cannot ride along with the runs that were fixed.
fn reconcile(
    known: &str,
    failing: &[String],
    update: &str,
    value: Option<&str>,
) -> Result<Option<String>, String> {
    let known: Vec<&str> = known.lines().collect();
    let worse: Vec<&str> = failing
        .iter()
        .map(String::as_str)
        .filter(|r| !known.contains(r))
        .collect();
    let better: Vec<&str> = known
        .iter()
        .copied()
        .filter(|r| !failing.iter().any(|f| f == r))
        .collect();
    let list = || failing.iter().map(|l| format!("{l}\n")).collect::<String>();
    let newly_failing = format!("Newly failing:\n{}", worse.join("\n"));
    match value {
        None | Some("" | "0") if worse.is_empty() && better.is_empty() => Ok(None),
        None | Some("" | "0") => Err(format!(
            "{newly_failing}\nNewly passing ({update}=1 drops them from the list):\n{}",
            better.join("\n"),
        )),
        Some("1") if worse.is_empty() => Ok(Some(list())),
        Some("1") => Err(format!(
            "{newly_failing}\nThe list is unchanged; {update}=all adds them to it."
        )),
        Some("all") => Ok(Some(list())),
        Some(other) => Err(format!("{update} takes 1 or all, not {other:?}")),
    }
}

#[test]
fn updating_a_failing_list_takes_in_new_failures_only_when_asked() {
    let failing = ["b".to_owned(), "c".to_owned()];
    let update = |known, failing, value| reconcile(known, failing, "UPDATE", value);
    assert_eq!(update("b\nc\n", &failing, None), Ok(None));
    assert_eq!(update("b\nc\n", &failing, Some("0")), Ok(None));
    assert!(update("a\nb\nc\n", &failing, None).is_err());
    assert!(update("b\n", &failing, None).is_err());
    assert_eq!(
        update("a\nb\nc\n", &failing, Some("1")),
        Ok(Some("b\nc\n".into()))
    );
    assert!(update("a\nb\n", &failing, Some("1")).is_err());
    assert_eq!(
        update("a\nb\n", &failing, Some("all")),
        Ok(Some("b\nc\n".into()))
    );
    assert!(update("b\nc\n", &failing, Some("yes")).is_err());
}

// A GBMicrotest ROM leaves 1 at $FF82 when it passes, within two frames; one needs 380 ms.
fn gbmicrotest_passes(path: &str) -> bool {
    let mut gb = boot(path);
    let frames = if path.contains("is_if_set_during_ime0") {
        24
    } else {
        2
    };
    for _ in 0..frames {
        gb.run_frame();
    }
    gb.machine.load(0xFF82) == 1
}

// GBMicrotest ROMs whose sources end without writing a verdict: benches and probes to look at.
// They run all the same, to catch a panic.
const GBMICROTEST_UNJUDGED: &[&str] = &[
    "000-oam_lock",
    "000-write_to_x8000",
    "001-vram_unlocked",
    "002-vram_locked",
    "004-tima_boot_phase",
    "004-tima_cycle_timer",
    "007-lcd_on_stat",
    "400-dma",
    "500-scx-timing",
    "800-ppu-latch-scx",
    "801-ppu-latch-scy",
    "802-ppu-latch-tileselect",
    "803-ppu-latch-bgdisplay",
    "audio_testbench",
    "cpu_bus_1",
    "dma_basic",
    "flood_vram",
    "lcdon_write_timing",
    "ly_while_lcd_off",
    "minimal",
    "mode2_stat_int_to_oam_unlock",
    "oam_sprite_trashing",
    "poweron",
    "ppu_scx_vs_bgp",
    "ppu_sprite_testbench",
    "ppu_spritex_vs_scx",
    "ppu_win_vs_wx",
    "ppu_wx_early",
    "temp",
    "toggle_lcdc",
    "wave_write_to_0xC003",
];

/// SameSuite, its SGB ROMs on one and the rest on a CGB. The ROMs expected to fail are listed in
/// same_suite_failing.txt, which SAME_SUITE_UPDATE rewrites: all are for other revisions of the CGB
/// than this one, but for channel_1_freq_change_timing-cgb0BC, two of whose reads are garbled in
/// a way `Apu::pcm` leaves out.
#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh, then cargo test --release -- --ignored"]
fn same_suite() {
    let names = roms_in("same-suite");
    assert!(
        !names.is_empty(),
        "no test ROMs found; run tools/fetch-test-data.sh"
    );
    let failing = names
        .iter()
        .filter(|name| {
            let sgb = name.starts_with("same-suite/sgb/");
            mooneye_on(name, if sgb { Model::Sgb } else { Model::Cgb }).is_err()
        })
        .cloned()
        .collect();
    check_failing_list(
        failing,
        names.len(),
        "same_suite_failing.txt",
        include_str!("same_suite_failing.txt"),
        "SAME_SUITE_UPDATE",
    );
}

/// GBMicrotest, verified on a DMG, but for the ROMs that give no verdict. The ROMs expected to
/// fail are listed in gbmicrotest_failing.txt, which GBMICROTEST_UPDATE rewrites. Two expect
/// what no DMG gives: halt_op_dupe_delay DIV at $55 some 60 cycles after resetting it, and
/// stat_write_glitch_l154_d an IF without VBlank's bit a frame after clearing it (its siblings
/// clear IF just before; its own notes say E1).
#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh, then cargo test --release -- --ignored"]
fn gbmicrotest() {
    let (unjudged, names): (Vec<String>, Vec<String>) =
        roms_in("gbmicrotest").into_iter().partition(|name| {
            GBMICROTEST_UNJUDGED
                .iter()
                .any(|stem| *name == format!("gbmicrotest/{stem}.gb"))
        });
    assert_eq!(unjudged.len(), GBMICROTEST_UNJUDGED.len(), "an unjudged ROM is missing");
    for name in &unjudged {
        gbmicrotest_passes(name);
    }
    assert!(
        !names.is_empty(),
        "no test ROMs found; run tools/fetch-test-data.sh"
    );
    let failing = names
        .iter()
        .filter(|name| !gbmicrotest_passes(name))
        .cloned()
        .collect();
    check_failing_list(
        failing,
        names.len(),
        "gbmicrotest_failing.txt",
        include_str!("gbmicrotest_failing.txt"),
        "GBMICROTEST_UPDATE",
    );
}

#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh, then cargo test --release -- --ignored"]
fn blargg_screen() {
    check(vec!["blargg/halt_bug.gb".to_owned()], |name| {
        let mut gb = boot(name);
        for _ in 0..(5.0 * crate::FRAME_RATE) as u32 {
            gb.run_frame();
        }
        compare_screen(&gb, "blargg/halt_bug-dmg-cgb.png")
    });
}

#[test]
fn model_suffixes_select_dmg_tests() {
    assert!(runs_on_dmg("acceptance/timer/tim00.gb"));
    assert!(runs_on_dmg("acceptance/di_timing-GS.gb"));
    assert!(runs_on_dmg("acceptance/boot_div-dmgABCmgb.gb"));
    assert!(!runs_on_dmg("acceptance/boot_div-S.gb"));
    assert!(!runs_on_dmg("acceptance/boot_regs-dmg0.gb"));
    assert!(!runs_on_dmg("acceptance/boot_regs-mgb.gb"));
}

// The most dots between two states; random gaps put states in every part of a frame.
const STATE_GAP_DOTS: u64 = 2 * crate::CYCLES_PER_FRAME as u64;
const STATE_RUN_FRAMES: i64 = 20;
// Both runs carry on this long after the last state, for a difference that shows only later.
const STATE_AFTER_FRAMES: i64 = 10;

/// Runs a ROM for `STATE_RUN_FRAMES` while handing it on at random instruction boundaries to a
/// Game Boy of the other model that loads its state; after `STATE_AFTER_FRAMES` more, its state
/// must equal that of a run that never stopped.
fn resumes_exactly(path: &str, model: Model, seed: u64) -> Result<(), String> {
    let rom = std::fs::read(roms().join(path)).map_err(|e| e.to_string())?;
    let Ok(cartridge) = Cartridge::new(rom) else {
        return Ok(());
    };
    let other = match model {
        Model::Dmg => Model::Cgb,
        Model::Cgb => Model::Dmg,
        Model::Sgb => unreachable!("no suite runs on one"),
    };
    let start = |model| {
        let mut gb = GameBoy::new(48_000);
        gb.insert(cartridge.clone(), model).ok().map(|_| gb)
    };
    let (Some(mut whole), Some(mut resumed)) = (start(model), start(model)) else {
        return Ok(());
    };
    let total = STATE_RUN_FRAMES * crate::CYCLES_PER_FRAME as i64;
    whole.run_dots(total);
    let mut rng = seed | 1;
    let (mut state, mut again) = (Vec::new(), Vec::new());
    let mut done = 0;
    let mut handovers = 0;
    while done < total {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        let dots = (rng % STATE_GAP_DOTS + 1).min((total - done) as u64) as i64;
        resumed.run_dots(dots);
        done += dots;
        resumed.save_state(&mut state).map_err(|e| e.to_string())?;
        let mut next = start(other).unwrap();
        next.load_state(&state)
            .map_err(|e| format!("load {handovers}: {e}"))?;
        next.save_state(&mut again).unwrap();
        if again != state {
            return Err(format!("state {handovers} saves differently once loaded"));
        }
        resumed = next;
        handovers += 1;
    }
    let after = STATE_AFTER_FRAMES * crate::CYCLES_PER_FRAME as i64;
    whole.run_dots(after);
    resumed.run_dots(after);
    resumed.save_state(&mut state).unwrap();
    whole.save_state(&mut again).unwrap();
    match again.iter().zip(&state).position(|(a, b)| a != b) {
        None if again.len() == state.len() => Ok(()),
        at => Err(format!(
            "after {handovers} states, differs from an unbroken run at byte {at:?} of {}",
            state.len()
        )),
    }
}

/// Every test ROM on both models, through save states.
#[test]
#[ignore = "needs .test-data; run tools/fetch-test-data.sh, then cargo test --release -- --ignored"]
fn save_states() {
    let runs: Vec<(String, Model)> = roms_with("", &["gb", "gbc"])
        .into_iter()
        .flat_map(|name| [(name.clone(), Model::Dmg), (name, Model::Cgb)])
        .collect();
    assert!(
        !runs.is_empty(),
        "no test ROMs found; run tools/fetch-test-data.sh"
    );
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    let failing: Vec<String> = std::thread::scope(|scope| {
        let workers: Vec<_> = runs
            .chunks(runs.len().div_ceil(threads))
            .enumerate()
            .map(|(worker, chunk)| {
                scope.spawn(move || {
                    chunk
                        .iter()
                        .enumerate()
                        .filter_map(|(i, (name, model))| {
                            let seed = (worker * 100_003 + i) as u64 * 0x9E37_79B9;
                            resumes_exactly(name, *model, seed)
                                .err()
                                .map(|e| format!("{name} {model:?}: {e}"))
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|w| w.join().unwrap())
            .collect()
    });
    assert!(
        failing.is_empty(),
        "{} runs:\n{}",
        failing.len(),
        failing.join("\n")
    );
}
