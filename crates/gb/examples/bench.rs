//! Times the core:
//! `cargo run --release --example bench -- <rom> [auto|dmg|cgb] [frames] [warm] [play|free]`.
//! Prints µs, and on macOS host cycles and instructions, a frame over the timed frames only.
use intact_gb::{Buttons, Cartridge, GameBoy, Model};

// Buttons to get past title screens and move about.
fn script(f: u32) -> Buttons {
    let (q, r) = ((f / 120) % 4, f % 120);
    Buttons {
        start: f % 240 < 4,
        a: (20..24).contains(&(f % 40)),
        b: (150..154).contains(&(f % 300)),
        right: q == 0 && r < 60,
        up: q == 1 && r < 30,
        left: q == 2 && r < 60,
        down: q == 3 && r < 30,
        select: false,
    }
}

#[cfg(target_os = "macos")]
fn counters() -> (u64, u64) {
    #[repr(C)]
    struct RusageInfoV4 {
        fields: [u64; 37],
    }
    unsafe extern "C" {
        fn proc_pid_rusage(pid: i32, flavor: i32, buffer: *mut RusageInfoV4) -> i32;
        fn getpid() -> i32;
    }
    let mut info = RusageInfoV4 { fields: [0; 37] };
    // Flavor 4 is RUSAGE_INFO_V4; ri_instructions and ri_cycles are words 31 and 32.
    unsafe { proc_pid_rusage(getpid(), 4, &mut info) };
    (info.fields[32], info.fields[31])
}

#[cfg(not(target_os = "macos"))]
fn counters() -> (u64, u64) {
    (0, 0)
}

fn main() {
    let mut args = std::env::args().skip(1);
    let rom = std::fs::read(args.next().expect("a ROM's path")).expect("the ROM");
    let cartridge = Cartridge::new(rom).expect("a cartridge");
    let model = match args.next().as_deref() {
        Some("cgb") => Model::Cgb,
        Some("dmg") => Model::Dmg,
        _ => Model::for_cartridge(&cartridge),
    };
    let frames: u32 = args.next().and_then(|n| n.parse().ok()).unwrap_or(3000);
    let warm: u32 = args.next().and_then(|n| n.parse().ok()).unwrap_or(0);
    let play = args.next().as_deref() == Some("play");
    let mut gb = GameBoy::new(48000);
    gb.insert(cartridge, model).expect("a mapper the core has");
    let hash = std::env::var_os("BENCH_HASH").is_some();
    let (mut last, mut changed) = (0u64, 0u32);
    let mut audio = Vec::new();
    let mut run = |gb: &mut GameBoy, f: u32| {
        if play {
            gb.set_buttons(script(f));
        }
        gb.run_frame();
        audio.clear();
        gb.drain_audio(&mut audio);
        if hash {
            let h = gb.frame().iter().fold(0xCBF2_9CE4_8422_2325u64, |h, &b| {
                (h ^ b as u64).wrapping_mul(0x100_0000_01B3)
            });
            changed += (h != last) as u32;
            last = h;
        }
    };
    for f in 0..warm {
        run(&mut gb, f);
    }
    let (c0, i0) = counters();
    let started = std::time::Instant::now();
    for f in warm..warm + frames {
        run(&mut gb, f);
    }
    let each = started.elapsed().as_secs_f64() * 1e6 / frames as f64;
    let (c1, i1) = counters();
    drop(run);
    if hash {
        println!("changed {changed}");
    }
    let n = frames as f64 * 1e3;
    println!(
        "{each:.1} us {:.1} kcyc {:.1} kins",
        (c1 - c0) as f64 / n,
        (i1 - i0) as f64 / n
    );
}
