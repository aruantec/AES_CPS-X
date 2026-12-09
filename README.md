# AruanCPSX

AES Oxide - Capcom CPS-1 / CPS-2 / CPS-3 arcade emulator core in Rust

A standalone library crate. The host opens a zipped romset, drives
`Machine::run_frame`, pulls the 384x224 framebuffer and 48 kHz stereo
audio, and feeds panel inputs back in.

Implemented clean-room from public hardware documentation, the games'
own code and ROM contents. No per-game tables: each set's layout is
derived from the romset.

## Features

- One `machine::Machine` front for all three boards, with frames,
  audio, save states, EEPROM/NVRAM, vertical-monitor detection and
  debug reports
- **CPS-1**: 68000 + Z80, YM2151 + OKI MSM6295 sound, scroll and
  sprite layers. QSound boards are supported; their Kabuki-encrypted
  sound program and Pang! 3's program cipher are recovered from the
  ROMs on first launch (cancellable, with progress)
- **CPS-2**: program decryption from the set's `.key` file, QSound,
  64x16 EEPROM, six-button panels
- **CPS-3**:
  - SH-2 core; cipher keys derived from each board BIOS.
  - No-CD boot: the game installed in flash runs directly.
  - Character and palette DMA with graphics decompression.
  - Video: zooming sprites, tilemaps, the text/HUD layer and
    full-screen zoom.
  - 16-voice PCM sound and the cart EEPROM.
  - Verified with SFIII, 2nd Impact, 3rd Strike, JoJo, JoJo's Bizarre
    Adventure and Red Earth.
- Separate crates for the 68000, Z80 and SH-2 CPU cores, the sound chips
  and the save-state serializer

## Usage

```rust
use aruancpsx::{cps2::Inputs, cps3::Cps3, cps3rom, machine::Machine};

let mut m = Machine::Cps3(Box::new(Cps3::new(cps3rom::load_cps3("sfiii3.zip".as_ref())?)));
m.enable_sound();
while m.booting().is_some() {   // CPS-3 BIOS checks (~14 s): run flat out
    m.run_frame();
}
m.set_inputs(Inputs { p1: 0, p2: 0, system: 0x01 }); // coin 1
m.run_frame();
let picture = m.framebuffer();  // 384x224, 0x00RRGGBB
let audio = m.take_audio();     // interleaved stereo i16, 48 kHz
```

`machine::is_cps2` / `machine::is_cps3` tell the boards apart;
`rom::load_cps1`, `cps2rom::load_cps2` and `cps3rom::load_cps3` load
the sets.

Inputs (active high, the same for every board): `p1` / `p2` bit 0
right, 1 left, 2 down, 3 up, 4-9 buttons 1-6; `system` bit 0 coin 1,
1 coin 2, 2 service, 4 start 1, 5 start 2. CPS-1 boards use buttons
1-3.

## Building

```sh
cargo build --release
cargo test --release
cargo run --release --example cps3shot -- <set.zip> <out prefix> 2000 4000
```

Board tests skip when romsets are unavailable; set `CPS1_ROMS`,
`CPS2_ROMS` and `CPS3_ROMS` to the folders holding the zips.
`examples/` holds the headless probes: frame runs, PNG screenshots,
input and register tracing, WAV capture, and save-state replay
(`loadstate`).

Known gaps: CPS-3 shadow/transparency effects are drawn opaque and its
sound output rate is an estimate. CPS-1 has no raster interrupts.

## License

MIT. Third-party material: see `THIRD_PARTY_NOTICES.md`. No ROMs are
included.
