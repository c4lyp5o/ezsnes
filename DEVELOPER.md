# ezsnes developer guide

How to build ezsnes, test it, find your way around the code and cut a release.
[README.md](README.md) is for players.

## Build from source

You need [Rust](https://rustup.rs), the current stable release. On Linux you
also need the window libraries:

```sh
sudo apt install pkg-config libx11-dev libxcursor-dev libxrandr-dev libxi-dev libxkbcommon-dev libwayland-dev
```

Build the headless program:

```sh
cargo build --release
```

The default build has no window and no GUI libraries. It runs a game for a
number of frames and writes what it made:

```sh
./target/release/ezsnes --rom game.sfc --frames 600 --dump frame.png --wav sound.wav
```

The same inputs give the same bytes, every time. Save states work here too,
and a resumed run matches an uninterrupted one byte for byte:

```sh
./target/release/ezsnes --rom game.sfc --frames 10 --save-state s.state
./target/release/ezsnes --rom game.sfc --load-state s.state --frames 5 --dump out.png
```

Build and start the launcher and sound-capable window:

```sh
cargo build --release --features window
./target/release/ezsnes
./target/release/ezsnes --ui --rom game.sfc
```

`--window` remains the picture-only window (use `--wav` for sound).

Sound on Windows goes through WASAPI (`cpal`). On Linux it is piped to
`pacat`, `pw-cat` or `aplay`, so nothing is linked for it. macOS has no sound
yet.

`--filter xbr --dump-scale 4` writes a larger PNG through a picture filter. `ezsnes --help` lists every option.

### Android

You need the Android SDK with NDK 27, JDK 17 or newer, Gradle 8.14 and
[cargo-ndk](https://github.com/bbqsrc/cargo-ndk).

1. Add the Android targets and cargo-ndk:

   ```bash
   rustup target add aarch64-linux-android x86_64-linux-android
   cargo install cargo-ndk --locked
   ```

2. Build the APK:

   ```bash
   cd android
   gradle assembleRelease
   ```

You should see `BUILD SUCCESSFUL`. The APK is
`android/app/build/outputs/apk/release/app-release.apk`. Gradle runs cargo-ndk
first, for 64-bit Arm phones and x86_64 emulators.

The APK is signed with your own key when `android/keystore.properties`
exists. It names the key file and its passwords, one per line:
`storeFile=/home/you/keys/upload.jks`, `storePassword=…`, `keyAlias=…`,
`keyPassword=…`. Without it the APK is signed with your debug key. Git
ignores both files.

### Command line

| Option | Does |
| --- | --- |
| `--rom PATH` | The SNES ROM image (`.sfc` or `.smc`; LoROM or HiROM), or a `.zip` holding one (stored or deflated). A 512-byte copier header is stripped |
| `--frames N` | Frames to emulate (default 60; 0 = until a stop key) |
| `--dump PATH` | Write the final frame as an RGB PNG |
| `--dump-scale N` | Upscale the `--dump` picture 1-8 times (default 1) |
| `--filter NAME` | Picture filter for `--window` and `--dump`: `nearest`, `scale2x`, `xbr`, `fsr`, `crt` or `ntsc` |
| `--ui` | Open the launcher with a ROM browser, pause menu and game window. A window build with no arguments opens it too |
| `--window` | Open the simple picture-only window (needs `--features window`) |
| `--scale N` | Window integer scale, 1-8 (default 2) |
| `--fps N` | Frame-rate cap; 60.0988 is the SNES's real speed, 0 is no cap |
| `--wav PATH` | Write captured APU audio as a stereo 32,040 Hz WAV |
| `--save-state PATH` | Write a save state after the last frame |
| `--load-state PATH` | Load a save state before running (the ROM must match) |
| `--save-ram PATH` | Write the battery save after the last frame |
| `--load-ram PATH` | Load a battery save before reset |
| `--cheat CODE` | Use a cheat code: `7E0DBE63` or `DD62-6D61`. Can be given again |
| `--quiet` | Suppress progress output |
| `--version`, `-V` | Print the version |

## Test

```sh
cargo test
cargo test --features window
cargo clippy --all-targets -- -D warnings
cargo clippy --all-targets --features window -- -D warnings
```

The Android app's logic is plain Rust and its tests run on any computer:

```sh
cd android
cargo test
cargo clippy --all-targets -- -D warnings
cargo clippy --target aarch64-linux-android -- -D warnings
```

CI runs the first four on Linux, Windows and macOS, and the Android ones on
Linux. The tests build their own tiny ROM
images, so no game is needed. Never commit a game ROM, or a picture or sound
made from one.

### Full CPU vector suites

`cargo test` runs a small sample of the SingleStepTests vectors. The full
suites are a bigger fixture you generate yourself with the tools in `tools/`:

```sh
EZSNES_SST=/path/to/sst_full.bin cargo test --release --test cpu_sst
EZSNES_SPC_SST=/path/to/sst_spc.bin cargo test --release --test spc700_sst
```

You should see `sst: 10240 cases, 0 failed` and `sst-spc: 51200 cases, 0 failed`.
The fixtures are built from the SingleStepTests JSON slices with
`tools/sst_to_bin.py` (65816) and `tools/sst_spc_to_bin.py` (SPC700).

## How the code fits together

`src/` is one crate: the library (`ezsnes::…`) and the `ezsnes` program.

| Module | Holds |
| --- | --- |
| `cartridge` | `.sfc`/`.smc` parsing, LoROM/HiROM/ExHiROM mapping, SRAM, copier-header strip |
| `romzip` | Read a `.zip`: stored and deflated entries, CRC-32 checked; a built-in DEFLATE decoder, no crate |
| `cpu`, `decode` | The 65816 core and its generated decode table |
| `ppu` | The picture chip: registers, VRAM/CGRAM/OAM, BG modes, sprites, windows, colour math, rendering a line at a time |
| `sa1` | The SA-1 cartridge chip: a second `cpu` on its own bus, ROM and RAM mapping, DMA, tile conversion, arithmetic, timer |
| `superfx` | The SuperFX cartridge chip (GSU): its processor, caches and buffers, pixel drawing, registers |
| `dsp1` | The DSP-1 cartridge chip: arithmetic, rotation and projection commands, its two registers |
| `cx4` | The CX4 cartridge chip: its processor, program cache, DMA, registers, and the table of numbers built into it |
| `sdd1` | The S-DD1 cartridge chip: ROM blocks, unpacking graphics during DMA |
| `spc700` | The S-SMP CPU (bus-agnostic, cycle-exact against SST) |
| `dsp` | The S-DSP: voices, BRR samples, Gaussian interpolation, envelopes, echo |
| `apu` | 64K APU RAM, I/O ports, the three timers, the DSP register file, the IPL boot ROM |
| `machine` | The CPU's address bus (WRAM, PPU, APU ports, DMA), interrupts, the frame loop, save states |
| `state` | Little-endian save-state reader/writer |
| `rewind` | The last 15 seconds: one whole snapshot, and the bytes in which each older one differs |
| `video` | Picture filters, on the CPU across threads |
| `pace` | Holding the game to a frame rate or to the screen's refresh, and the fast-forward speeds |
| `frame`, `present`, `cli` | The finished picture and PNG output, the optional window, the argument parser |
| `ui` | The menus and front end: `fb`, `font`, `draw`, `widgets`, `config`, `audio`, `pad`; `gamepad` and `app` behind `--features window` |

Each chip owns its state; only `machine` connects them. The CPU bus is a trait
so CPU tests can use a fake bus.

`android/` is a separate Cargo workspace and Gradle project.
`android/src/app.rs` is the whole app as a state machine with no Android in
it: touch, keys and file picks go in, a picture and sound come out. `layout`
places the touch buttons, `overlay` draws them, `store` keeps files, and
`platform` is the Android side (event loop, window, sound). `EzActivity.java`
adds full screen, the file picker and the Back button.

### Timing

The CPU is clocked by bus accesses (one per cycle). A scanline is ~227 CPU
cycles (341 dots at 4 master clocks, 6 master clocks per CPU cycle); a frame
is 262 scanlines. The frame loop runs CPU instructions and advances the
scanline clock by the cycles they consumed. VBlank starts at V=225 (NMI), ends
at V=0; the H/V IRQ is checked at every scanline.

A visible line is rendered from the register state as the machine clock passes
through it: with no mid-line writes the whole line is rendered at its end, and
a register write mid-line flushes the columns already behind the beam first.
Timing is scanline-driven, not dot-exact.

The machine clocks the SPC700 from the 65816's cycle count at the real
1024:3579 ratio. The budget is a signed balance so whole-instruction overshoot
is repaid on the next call rather than lost.

### Save states

`Machine::save()` returns a versioned blob (`EZSNESST4`; versions 1 to 3 still load) that starts with the
ROM's 64-bit id, so a state never loads into another game. The ROM itself is
not stored. `Machine::load()` checks everything it reads and refuses truncated,
foreign or trailing data.

## Which games run

Games run when they use a plain LoROM, HiROM or ExHiROM cartridge, or one with
an SA-1 chip (chipset byte $32, $34 or $35), a SuperFX ($13 to $1A), a DSP-1
($03 to $05), an S-DD1 ($43 or $45) or a CX4 ($F3). The mapping comes from where
the internal header is: $7FC0 is LoROM, $FFC0 is HiROM, $40FFC0 is ExHiROM (as
is $FFC0 with map mode 0x25 or 0x35). Nothing in the file says which, so
`find_header` scores each place on the checksum and its complement, the map-mode byte (0x20/0x30 LoROM,
0x21/0x31 HiROM), a printable title and the reset vector. LoROM wins a tie.

A cartridge that declares another coprocessor (SPC7110, OBC1, S-RTC, ST010,
Super Game Boy, Satellaview) is refused
when it loads, and the message names the chip where the header byte says so
(an unrecognised 0xFx code is reported as "custom"). Map modes 0x2A/0x3A, the
SPC7110's, are refused the same way. A 512-byte copier header on an old `.smc` dump is
stripped, so a headered and a plain copy of the same game render the same.

The DSP-2, DSP-3 and DSP-4 share the DSP-1's chipset bytes, but are in one
game each, so they are told apart by the title and refused too.

### Accuracy

| Check | Result |
| --- | --- |
| SingleStepTests 65816 (native and emulation mode, all 256 opcodes) | 10,240 cases, 0 failed |
| SingleStepTests SPC700 (all 256 opcodes) | 51,200 cases, 0 failed |

The 65816 vectors check registers, memory, and the exact bus-cycle order
(dummy reads, the two halves of a 16-bit access, M/X width). The SPC700
vectors check registers, RAM and the exact bus-cycle trace.

Not modelled: dot-exact PPU timing, the extra line of an interlaced field, PAL,
and the coprocessor chips above. Of a 239-line (overscan) picture you see the
middle 224 lines. The SA-1 runs without the waits it has when both
processors use the same memory, so it is a little faster than the real one.

The DSP-1 is written from its public documentation and from the geometry,
without the chip's own program. Its rounding was matched against the numbers of
another emulator, thousands of random inputs per command. The arithmetic,
rotation and attitude commands give the same numbers, except that lengths over
32767 are clipped. The angle and view commands are usually within 1 or 2 units;
where they are further off, the point is near the horizon or off the screen. It
answers at once, where the real chip makes the CPU wait, and the ROM dump
command (1F) returns zeros.

The SuperFX port was compared with the ares processor it comes from: 80,000
random programs left the same registers, caches, clocks and RAM in both.

The CX4 and S-DD1 were compared with ares in the same way. After random CX4
programs, DMAs and register writes (52,800 checks) both had the same registers,
RAM, flags and clock; 400 packed S-DD1 streams came out the same. The CX4's
built-in numbers are calculated, and equal those of a real chip. While the CX4
has the ROM the console still reads it here; the real one gets the chip's
vectors.

17 games have been run, for a few minutes each: Super Mario World, Super
Mario All-Stars, A Link to the Past, Super Bomberman 5, Ogre Battle, Ultimate
Mortal Kombat 3, Super Mario RPG (SA-1), Super Mario Kart and Pilotwings
(DSP-1), Star Fox, Yoshi's Island and Doom (SuperFX), Mega Man X2 and X3 (CX4),
Star Ocean and Street Fighter Alpha 2 (S-DD1), and Tales of Phantasia (ExHiROM).

The sound was compared with the ares DSP on what 17 games send to it: a minute
each, 65 million values, every register and memory write at its own cycle. All
are identical.

The picture has also been compared with the reference pictures of 83 public
test programs by PeterLemon (krom): 72 differ in under 1% of the pixels. The
other 11 move, wait for a button, or have a reference that is shifted. With the
right button pressed, the mode 3 mosaic matches exactly. In the mode 5 mosaic
the reference has blocks half as wide; ezsnes follows ares and fullsnes, which
count full pixels. Neither set is in the repository.

### Speed

Run the benchmark. It builds its own test programs, so you need no game:

```sh
cargo run --release --example bench
```

You should see one line per workload. On an Intel i5-6500T (2015) they range
from about 700 frames per second (colour math, hi-res) to 1,400 (a game asleep
until VBlank), 12 to 23 times real time. Timings swing with what else the
machine is doing, so measure on a quiet core. For changes under 5%, compare
`perf stat -e cycles:u` instead of the times.

These were measured and are not used, so you need not try them again without a
new reason:

| Idea | Result |
| --- | --- |
| `target-cpu` x86-64-v2, v3 or native | -2%, +1% and -5% frame time; the binary would not run everywhere |
| AVX2 renderer picked at run time | 27-64% more cycles: tiles are written 8 bytes at a time, which stalls wider loads |
| Profile-guided optimisation | 1% slower to 5% faster, for a three-stage build |
| `opt-level = 2` | 30% slower |
| Higher inlining threshold | within noise |
| Fixed-size arrays for WRAM and VRAM | within noise |
| Specialised SPC700 handlers, lazy timers | within noise |
| Drawing on a second core | not built; at best about half the frame time, for two busy cores |

## Release

1. Set the new version in `Cargo.toml` and `android/Cargo.toml`, then refresh
   the lockfiles:

   ```sh
   cargo update -p ezsnes --offline
   (cd android && cargo update -p ezsnes -p ezsnes-android --offline)
   ```

2. If a dependency changed since the last release, write its licence texts
   anew: `python3 tools/crate_notices.py`.
3. In `CHANGELOG.md`, move what is under `## [Unreleased]` to a new
   `## [X.Y.Z] - YYYY-MM-DD` section. It becomes the release notes.
4. Build every platform without publishing: run the **release** workflow by
   hand from the Actions tab, or:

   ```sh
   gh workflow run release.yml --ref master
   ```

5. When it passes, tag and push:

   ```sh
   git tag vX.Y.Z
   git push origin vX.Y.Z
   ```

You should see a release with Linux (x86_64, arm64), Windows, macOS (Arm and
Intel) and Android files and `SHA256SUMS`. The APK is signed with your key when
the four `ANDROID_…` secrets named in `release.yml` are set.
