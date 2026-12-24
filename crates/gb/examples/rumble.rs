//! Prints how much of each frame a rumble cartridge's motor ran, while buttons are pressed at
//! random: `cargo run --release --example rumble -- <frames> <rom>`.
use intact_gb::{Buttons, Cartridge, GameBoy, Model};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        eprintln!("usage: cargo run --release --example rumble -- <frames> <rom>");
        std::process::exit(2);
    }
    let frames: u32 = args[1].parse().unwrap();
    let rom = std::fs::read(&args[2]).unwrap();
    let mut gb = GameBoy::new(48000);
    gb.insert(Cartridge::new(rom).unwrap(), Model::Cgb).unwrap();
    let mut seed = 1u32;
    let mut line = String::new();
    for frame in 0..frames {
        if frame % 7 == 0 {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let bit = |n: u32| seed >> (24 + n) & 1 != 0 && frame > 30;
            gb.set_buttons(Buttons {
                a: bit(4) || frame % 60 < 3,
                b: bit(5),
                left: bit(1),
                right: bit(0),
                start: frame % 120 < 3,
                ..Buttons::default()
            });
        }
        gb.run_frame();
        let rumble = gb.rumble();
        if rumble > 0.0 || !line.is_empty() {
            line.push_str(&format!("{:.2} ", rumble));
        }
        if line.len() > 100 || (rumble == 0.0 && !line.is_empty()) {
            println!("{frame:6}: {line}");
            line.clear();
        }
    }
}
