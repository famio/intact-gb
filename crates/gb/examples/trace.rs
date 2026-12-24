//! Prints a hash of everything the core does with each ROM under the paths given, for telling
//! whether a change altered behaviour: `cargo run --release --example trace -- <frames> <path>...`.
//! With `TRACE_FREE` set no buttons are pressed.
use intact_gb::{Buttons, Cartridge, GameBoy, Model};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

fn collect(path: &Path, out: &mut Vec<PathBuf>) {
    if path.is_dir() {
        for entry in std::fs::read_dir(path).unwrap() {
            collect(&entry.unwrap().path(), out);
        }
    } else if path.extension().is_some_and(|e| e == "gb" || e == "gbc") {
        out.push(path.into());
    }
}

fn mix(hash: &mut u64, bytes: &[u8]) {
    for chunk in bytes.chunks(8) {
        let mut word = [0; 8];
        word[..chunk.len()].copy_from_slice(chunk);
        *hash = (*hash ^ u64::from_le_bytes(word))
            .wrapping_mul(0x100_0000_01B3)
            .rotate_left(23);
    }
}

fn run(rom: &[u8], model: Model, frames: u32, free: bool) -> Option<u64> {
    let mut gb = GameBoy::new(48000);
    gb.insert(Cartridge::new(rom.to_vec()).ok()?, model).ok()?;
    let (mut hash, mut seed) = (0xCBF2_9CE4_8422_2325, 1u32);
    let (mut state, mut audio) = (Vec::new(), Vec::new());
    for frame in 0..frames {
        if frame % 7 == 0 && !free {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let bit = |n: u32| seed >> (24 + n) & 1 != 0 && frame > 30;
            gb.set_buttons(Buttons {
                right: bit(0),
                left: bit(1),
                up: bit(2),
                down: bit(3),
                a: bit(4),
                b: bit(5),
                select: bit(6) && bit(0),
                start: bit(7) && bit(1),
            });
        }
        gb.run_frame();
        if gb.save_state(&mut state).is_ok() {
            mix(&mut hash, &state);
        }
        mix(&mut hash, gb.frame());
        audio.clear();
        gb.drain_audio(&mut audio);
        for sample in &audio {
            mix(&mut hash, &sample.to_bits().to_le_bytes());
        }
    }
    Some(hash)
}

fn main() {
    let mut args = std::env::args().skip(1);
    let frames: u32 = args
        .next()
        .and_then(|n| n.parse().ok())
        .expect("a count of frames");
    let mut roms = Vec::new();
    for path in args {
        collect(Path::new(&path), &mut roms);
    }
    roms.sort();
    let free = std::env::var_os("TRACE_FREE").is_some();
    let next = AtomicUsize::new(0);
    let lines = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..std::thread::available_parallelism().map_or(4, |n| n.get()) {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    if index >= roms.len() {
                        return;
                    }
                    let rom = std::fs::read(&roms[index]).unwrap();
                    for (model, name) in [(Model::Dmg, "dmg"), (Model::Cgb, "cgb")] {
                        if let Some(hash) = run(&rom, model, frames, free) {
                            lines.lock().unwrap().push((index, name, hash));
                        }
                    }
                }
            });
        }
    });
    let mut lines = lines.into_inner().unwrap();
    lines.sort();
    for (index, model, hash) in lines {
        println!("{} {model} {hash:016x}", roms[index].display());
    }
}
