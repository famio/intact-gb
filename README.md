# intact-gb

A Game Boy, Game Boy Color and Super Game Boy emulator core in Rust. It has no window, no sound
output and no file access: you give it a cartridge and the buttons, and it gives you pictures and
sound. Its own code is all safe Rust, and it depends only on `intact-state`, which has no
dependencies.

```rust
use intact_gb::{Buttons, Cartridge, GameBoy, Model};

let cartridge = Cartridge::new(std::fs::read("game.gb")?)?;
let model = Model::for_cartridge(&cartridge);
let mut gb = GameBoy::new(48_000);
gb.insert(cartridge, model)?;
if let Ok(save) = std::fs::read("game.sav") {
    gb.load_battery_save(&save)?;
}

let mut audio = Vec::new(); // 48 kHz stereo, left and right in turn
loop {
    gb.set_buttons(Buttons { start: true, ..Buttons::default() });
    gb.run_frame();
    show(gb.frame()); // RGBA, gb.frame_size()
    audio.clear();
    gb.drain_audio(&mut audio);
    play(&audio);
}
```

Write `gb.battery_save()` to a file to keep a game's save. `cargo doc --open` has the rest.

## What it runs

- **Consoles:** Game Boy, Game Boy Color, and the Super Game Boy's colors, borders and multiplayer.
  Not the Super Game Boy's sound, nor the programs a game can send to the SNES.
- **Cartridges:** no mapper, MBC1 (and its multicarts), MBC2, MBC3 with its clock, MBC5 with
  rumble, MBC7 with its accelerometer, MMM01, HuC-1, HuC-3 with its clock and speaker, TAMA5, and
  the Pocket Camera. Not MBC6, nor unlicensed mappers.
- **Accessories:** the link cable, infrared, and the Game Boy Printer. `link::LinkedPair` runs two
  Game Boys in one program, and the `link` module carries a link between two.
- **Also:** save states, cheats, and the colors a Game Boy Color gives Game Boy games.

## Boot ROMs

None of Nintendo's code is included, and none is needed: a game can start as the boot ROM leaves
the console. `BootRom::builtin()` is a small one written for this library, and `BootRom::new`
takes your own dump.

## Accuracy

The tests run these suites, for the consoles this core follows (DMG and CGB-B/C). The ROMs are not
included: `tools/fetch-test-data.sh` downloads them, then
`cargo test --release -- --ignored --skip zz_write_state_fixtures` runs them all, which takes a while.

- All pass: blargg's CPU, timing, sound, OAM bug and interrupt time ROMs, mooneye-test-suite,
  dmg-acid2, cgb-acid2, cgb-acid-hell, and those of mealybug-tearoom with a reference picture.
- AGE: all pass, but the third phase of `oam-write-dmgC` is not judged.
- gambatte: every ROM that shows a hex result passes, and every one judged by whether it makes a
  sound. Those that come with only a picture are not judged.
- wilbertpol's fork of mooneye, its `acceptance` ROMs: all but 7 Game Boy Color ROMs, which test a
  later revision of the console.
- SameSuite: 71 of its 78 ROMs pass. Six of the rest are for other revisions of the console, and one
  goes by the garbled PCM12 reads of revisions up to CGB-C, which aren't emulated
  (`crates/gb/src/same_suite_failing.txt` lists them).
- GBMicrotest: all but 2 of the ROMs that report a result.

## Sources

Written chiefly from hardware documentation, above all [Pan Docs](https://gbdev.io/pandocs/), and
test ROMs. The source files name the documents each part follows.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT)
at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the
work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any
additional terms or conditions.
