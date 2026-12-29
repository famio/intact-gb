# intact-gb

A Game Boy, Game Boy Color and Super Game Boy emulator core in Rust. It has no window, no sound
output and no file access: you give it a cartridge and the buttons, and it gives you pictures and
sound. Its own code is all safe Rust, and it depends only on
[intact-state](https://crates.io/crates/intact-state), which has no dependencies.

It is still at 0.1, so the API may change.

## Getting started

```sh
cargo add intact-gb
```

It needs Rust 1.97 or later.

Then load a game, and run it a frame at a time:

```rust
use intact_gb::{Buttons, Cartridge, GameBoy, Model};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cartridge = Cartridge::new(std::fs::read("game.gb")?)?;
    let model = Model::for_cartridge(&cartridge);
    let mut gb = GameBoy::new(48_000); // the sound's sample rate
    gb.insert(cartridge, model)?;
    if let Ok(save) = std::fs::read("game.sav") {
        gb.load_battery_save(&save)?;
    }

    let mut audio = Vec::new();
    for _ in 0..600 { // about 10 seconds
        gb.set_buttons(Buttons { start: true, ..Buttons::default() });
        gb.run_frame();
        show(gb.frame(), gb.frame_size());
        gb.drain_audio(&mut audio);
        play(&audio);
        audio.clear();
    }

    if let Some(save) = gb.battery_save() {
        std::fs::write("game.sav", save)?;
    }
    Ok(())
}

// These two are yours to write, with whatever window and sound library you use.
fn show(_rgba: &[u8], (_width, _height): (usize, usize)) {}
fn play(_stereo: &[f32]) {} // left and right in turn
```

`cargo doc --open` describes the rest of the API.

Build with optimization: a debug build is many times slower. To keep your own program a debug build
and optimize only its dependencies, put this in its `Cargo.toml`:

```toml
[profile.dev.package."*"]
opt-level = 3
debug-assertions = false
```

## What it runs

- **Consoles:** Game Boy, Game Boy Color, and the Super Game Boy's colors, borders and multiplayer.
  Not the Super Game Boy's sound, nor the programs a game can send to the SNES.
- **Cartridges:** no mapper, MBC1 (and its multicarts), MBC2, MBC3 with its clock, MBC5 with
  rumble, MBC7 with its accelerometer, MMM01, HuC-1, HuC-3 with its clock and speaker, TAMA5, and
  the Pocket Camera. Not MBC6, nor unlicensed mappers.
- **Accessories:** the link cable, infrared, and the Game Boy Printer. `link::LinkedPair` runs two
  Game Boys in one program, and the `link` module carries a link between two.
- **Without a console:** `GamePak` is a cartridge on its own, for something else that reads and
  writes it, as the Nintendo 64's Transfer Pak does. It takes MBC1, MBC2, MBC3, MBC5 or no mapper.
- **Also:** save states, cheats, and the colors a Game Boy Color gives Game Boy games.

## Boot ROMs

None of Nintendo's code is included, and none is needed: a game can start as the boot ROM leaves
the console. `BootRom::builtin()` is a small one written for this library, and `BootRom::new`
takes your own dump.

## Accuracy

It passes nearly every test ROM it is run against. The few it fails mostly test other revisions of
the console: this core follows the original Game Boy (DMG) and the Game Boy Color's CPU revision C.

| Test suite | Result | Not passing |
|---|---|---|
| blargg: CPU, timing, sound, OAM bug, interrupt time | All pass | |
| mooneye-test-suite | All pass ¹ | |
| mooneye-test-suite, wilbertpol's fork (`acceptance`) | All but 7 | For a later Game Boy Color |
| dmg-acid2, cgb-acid2, cgb-acid-hell | All pass | |
| mealybug-tearoom-tests | All pass ¹ | |
| AGE | All pass ¹ | |
| gambatte | All pass ¹ | |
| SameSuite | 71 of 78 | 6 are for other revisions; 1 needs a flaw in reading PCM12 that isn't emulated |
| GBMicrotest | 480 of 482 ¹ | 2 expect values that look wrong for a real Game Boy |

¹ Of the ROMs these tests judge. They leave out:

- mooneye's and AGE's that are only for consoles or revisions this core doesn't follow
- mealybug-tearoom's without a reference picture, and a part of AGE's `oam-write-dmgC`
- gambatte's whose names give no value or sound to check for, most of which come with a picture
- GBMicrotest's 31 that report no result

The ROMs are not included. To run the tests yourself, which takes about half an hour:

```sh
tools/fetch-test-data.sh
cargo test --release -- --ignored --skip zz_write_state_fixtures
```

## Sources

Written chiefly from hardware documentation, above all [Pan Docs](https://gbdev.io/pandocs/), and
test ROMs. The source files name the documents each part follows.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT)
at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the
work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any
additional terms or conditions.

This project is not affiliated with Nintendo. Game Boy, Game Boy Color and Super Game
Boy are trademarks of Nintendo.
