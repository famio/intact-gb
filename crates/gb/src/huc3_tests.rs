use crate::{Cartridge, GameBoy, Model};

// A HuC-3 game that rings tone 0xC as Robopon does: 0xC and 1 into cells 0x26-0x27, extended
// command 0xE twice, each command run by clearing the semaphore. $D000 is set once the second
// command is sent and $D001 once the semaphore is ready again. The console's sound is off.
fn rom() -> Cartridge {
    let source = "
    org $100
    nop
    jp main
    org $150
main:
    ld sp, $FFFE
    xor a
    ldh [$26], a
    ld a, $46
    call command
    ld a, $52
    call command
    ld a, $3C
    call command
    ld a, $31
    call command
    ld a, $6E
    call command
    ld a, $6E
    call command
    ld a, 1
    ld [$D000], a
    call ready
    ld a, 1
    ld [$D001], a
done:
    jr done
; Runs command a and waits for it.
command:
    ld b, a
    call ready
    ld a, $0B
    ld [$0000], a
    ld a, b
    ld [$A000], a
    ld a, $0D
    ld [$0000], a
    ld a, $FE
    ld [$A000], a
    ret
ready:
    ld a, $0D
    ld [$0000], a
.wait:
    ld a, [$A000]
    bit 0, a
    jr z, .wait
    ret
";
    let mut rom = sm83_asm::assemble(source).unwrap();
    rom.resize(0x8000, 0);
    rom[0x147] = 0xFE;
    rom[0x149] = 3;
    rom[0x14D] = rom[0x134..0x14D]
        .iter()
        .fold(0u8, |x, &b| x.wrapping_sub(b).wrapping_sub(1));
    Cartridge::new(rom).unwrap()
}

#[test]
fn a_tone_plays_through_the_console_s_sound_and_holds_the_semaphore() {
    let mut gb = GameBoy::new(48_000);
    gb.insert(rom(), Model::Dmg).unwrap();
    let mut audio = Vec::new();
    let (mut rang, mut ready) = (None, None);
    for frame in 0..800 {
        gb.run_frame();
        audio.clear();
        gb.drain_audio(&mut audio);
        if rang.is_none() && gb.machine.load(0xD000) == 1 {
            rang = Some(frame);
            continue;
        }
        if ready.is_none() && gb.machine.load(0xD001) == 1 {
            ready = Some(frame);
        }
        let Some(rang) = rang else {
            assert!(audio.iter().all(|&s| s.abs() < 1e-3), "silent before the tone");
            continue;
        };
        if frame == rang + 1 {
            // The first beep: a square near 2731 Hz, 800 samples a frame.
            // Half-waves inside the beeps run about 48000 / 2731 / 2 = 8.8 samples.
            let left: Vec<f32> = audio.iter().step_by(2).copied().collect();
            let flips: Vec<usize> = (1..left.len())
                .filter(|&i| (left[i - 1] < 0.0) != (left[i] < 0.0))
                .collect();
            let mut runs: Vec<usize> = flips.windows(2).map(|w| w[1] - w[0]).collect();
            runs.sort();
            let half = runs[runs.len() / 2];
            assert!((8..=10).contains(&half), "{half} samples a half-wave");
            assert!(left.iter().any(|s| s.abs() > 0.05), "audible");
        }
    }
    let (rang, ready) = (rang.expect("never rang"), ready.expect("never ready again"));
    // 17 beeps 60 ms apart then 2.07 s to the next ring, three times: 9.1 s.
    let seconds = (ready - rang) as f64 / 59.7275;
    assert!((seconds - 9.099).abs() < 0.05, "busy {seconds} s");
    for _ in 0..3 {
        gb.run_frame();
    }
    audio.clear();
    gb.drain_audio(&mut audio);
    assert!(audio.iter().all(|&s| s.abs() < 0.05), "quiet once over");
}

#[test]
fn a_tone_carries_over_a_saved_state() {
    let mut gb = GameBoy::new(48_000);
    gb.insert(rom(), Model::Dmg).unwrap();
    while gb.machine.load(0xD000) != 1 {
        gb.run_frame();
    }
    gb.run_frame();
    let mut state = Vec::new();
    gb.save_state(&mut state).unwrap();
    let mut other = GameBoy::new(48_000);
    other.insert(rom(), Model::Dmg).unwrap();
    other.load_state(&state).unwrap();
    let (mut a, mut b) = (Vec::new(), Vec::new());
    for _ in 0..30 {
        gb.run_frame();
        other.run_frame();
        let level = |g: &GameBoy| {
            let now = g.machine.now();
            (now, g.machine.apu.cycle(), g.machine.mbc.as_ref().unwrap().speaker_level(now))
        };
        assert_eq!(level(&gb), level(&other), "the same tone, at the same place");
    }
    gb.drain_audio(&mut a);
    other.drain_audio(&mut b);
    // The loaded one samples on a grid of its own, so only how loud it is compares.
    let energy = |v: &[f32]| v[v.len() / 2..].iter().map(|s| s * s).sum::<f32>();
    let (a, b) = (energy(&a), energy(&b));
    assert!(b > 1.0 && (a - b).abs() < 0.1 * a, "{a} {b}");
}
