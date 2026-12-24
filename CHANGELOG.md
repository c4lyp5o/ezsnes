# Changelog

## [Unreleased]

### Added

- Support for the SA-1 cartridge chip, which games such as Super Mario RPG and
  Kirby Super Star use.
- Support for the SuperFX cartridge chip, which Star Fox and Yoshi's Island use.
- Support for the DSP-1 cartridge chip, which games such as Super Mario Kart and
  Pilotwings use.
- Support for the CX4 cartridge chip, which Mega Man X2 and X3 use, and for the
  S-DD1, which Star Ocean and Street Fighter Alpha 2 use.
- Support for very large (ExHiROM) cartridges, such as Tales of Phantasia.
- The mosaic effect (the blocky fades in Super Mario World and many others),
  direct colour, interlaced 448-line pictures, and colour blending in hi-res.
- An Android app (Android 8.0 or newer): touch controls with A, B, X, Y, L and
  R, gamepads, save states, fast-forward, filters, and it carries on where you
  left off.
- Gamepads on Linux and Windows, without setup. LB and RB are L and R, the
  triggers rewind and fast-forward, Back + Start opens the menu.
- Picture filters: Scale2x, xBR, FSR 1, CRT and NTSC composite (F2, the menu,
  or `--filter`).
- Speed x2, x4 and x8 (F or the menu), a frame-rate cap, window sizes, a sound
  switch, a status bar, a Controls screen, and the mouse in every menu.
- Quick save and load (F5, F9), F12 for a screenshot, P for the menu, and
  Backspace as a second Select key.
- `--save-ram`, `--load-ram` and `--version`.
- On Android the game follows the screen at 60 or 120 Hz, so scrolling has no
  hitch every few seconds. On a screen that also has other rates, such as 90 or
  144 Hz, the app asks for an even one.
- Cheats: Pro Action Replay, GameShark and Game Genie codes, a list for each
  game, on computers and Android. `--cheat` on the command line.

### Changed

- Rewind goes back 15 seconds in far less memory, and stays exact.
- Holding Tab runs as fast as the computer can, not 4x.
- In-game saves are written within seconds of a change, not only when you
  leave the game.
- Screenshots are PNG files, not PPM.
- A window build started with no arguments opens the launcher. `--scale` takes
  1 to 8 only.

### Speed

- PPU rendering ~2.8× faster on a frame-bound test ROM (600 frames: 3.2 s →
  1.15 s), byte-identical output checked against a 48-state hash. Background
  layers are decoded a tile row at a time instead of per pixel, disabled
  layers (not in TM/TS) are skipped instead of rendered and discarded, the
  priority chart and window mask are narrowed once per line, the no-colour-math
  path composites through a per-line CGRAM table, and the per-line scratch
  buffers are reused instead of copied (~5 KiB) on every call.
- ROM fetches go through a per-bank offset table built at load (no range
  checks, no modulo for power-of-two images); verified byte-for-byte against
  the old path for LoROM and HiROM.
- The UI reuses one sample buffer per frame instead of reallocating the DSP's
  sample vector.
- Whole frames are about 4-6x faster again on synthetic test programs (three
  backgrounds, 128 sprites and eight voices: 4.2 ms to 0.9 ms a frame).
  Checked frame by frame against the unoptimised code on 1,087 generated
  programs: save states and sound are byte-identical, apart from the fixes
  below.
  - PPU: layers are merged with SIMD-friendly depth buffers, windows are
    per-line masks, tile rows decode through a table, a layer on both screens
    is drawn once, each line looks only at its own sprites, and sprites no
    longer allocate memory per pixel.
  - CPU: every opcode has its own compiled handler, bus reads go through a
    page table, and loops that only wait (WAI,
    STP, polling $4212 or a WRAM flag) skip to the next scanline event.
  - APU: runs in batches, when the CPU touches a port or the frame ends.
    Silent voices skip sample interpolation.
  - Window: saving a rewind state and drawing the picture each take about a
    quarter of the time.

### Fixed

- Android: an in-game save is no longer lost when you reset within two seconds
  of making it, change games and come back, or the phone dies; a save that could
  not be written is tried again, and a save file that does not fit is kept.
- Bright see-through effects are no longer too dark: white blended half and
  half with white came out grey.
- Games that draw 239 lines are placed as on a TV, and get their VBlank at the
  right line. You see the middle 224 lines.
- Super Mario All-Stars takes your buttons. It asks port 1 if a controller is
  there, got "no", and listened to port 2.
- The story text of Yoshi's Island shows. HDMA channels switched on in the
  middle of a frame did nothing.
- Music keeps its pitch and speed. Whenever a game copied much data at the end
  of a frame, the sound chip ran ahead: up to 17% in A Link to the Past.
- Sound is clean and steady through the speakers. High notes came with false
  tones nearly as loud, and the pitch wavered by up to a third of a semitone.
- Notes start and change at the exact cycle the game's music program asks for,
  and the sound chip runs at its real 32,040 samples a second, not 31,958.
- Star Fox's changing sounds, which it writes while they play, are exact.
- Real games show a picture. Every game tried stayed black: an NMI or IRQ gave
  the program the wrong register width back, sound timers ran at the wrong
  speed or never fired, and the "joypad busy" bit of $4212 never came on.
- Colours and shapes are right. Tiles had their bitplanes swapped and 8bpp
  tiles lost half of theirs, mode 0 layers shared one palette, 16x16 tiles
  were misplaced, and the picture sat one line too high.
- Windows hide what is inside them, not what is outside, so fades, spotlights
  and status bars work.
- Background and sprite priorities follow the hardware, including BG3 on top
  in mode 1 and the sprite order set by $2103.
- Sprites: the second tile table, tile rows that wrap, the tall sizes, the
  word-wise OAM writes and the OAM address reset in VBlank.
- Colour math: each COLDATA write keeps the other channels, the backdrop takes
  part, sprite palettes 4-7 are the ones it applies to, and forced black can
  still be added to.
- Mode 7 matrix values are 16 bits, its scroll and centre are signed, and the
  multiplier at $2134-$2136 works.
- VRAM address remapping ($2115) and VRAM reads step the way the hardware does.
- A picture with both 256- and 512-dot lines keeps all its lines the same width.
- A register written in HBlank no longer changes the end of the line before.
- Reset restarts the sound chip too. A game reset from the menu could hang.
- A file that is not a SNES ROM, such as a picture, is refused. It used to
  start as garbage.
- Interrupts returned one byte past the interrupted instruction, so a game
  using NMI or IRQ soon ran off into garbage.
- General DMA: transfers longer than 511 bytes were cut short, the target
  register crept upwards during a transfer, modes 2, 3, 5, 6 and 7 used the
  wrong register order, and the CPU was charged about three times the real
  cost.
- HiROM games start. The loader took a game for LoROM unless its title was the
  text "SNES", read map mode $30 (fast LoROM) as HiROM, and laid out HiROM
  banks $00-$3F and $80-$BF as LoROM. The header is now found by its checksum,
  map mode, title and reset vector. HiROM save RAM also answers in banks
  $20-$2F and $A0-$AF.
- LoROM games over 2 MB read the wrong data from banks $40-$7D and $C0-$FF.
- A copier header is found on dumps with a real game title too.
- The automatic joypad read ($4218-$421B) had its bits in reverse, so most
  games saw the wrong buttons. The serial read ($4016/$4017) restarts when a
  game strobes it, and the two ports no longer share a counter.
- LoROM save RAM (banks $70-$7D and $F0-$FF) is mapped, for the CPU and DMA;
  games could not save. Its size comes from the save RAM byte of the header,
  not the ROM size byte. Battery files of the old size still load.
- The H timer raises an IRQ on every line at HTIME, and the H+V timer at HTIME
  on line VTIME. Both fired only once a frame, at the start of the line.
- An IRQ ends WAI even while interrupts are disabled, and the program goes on.
  It slept for ever, which could freeze a game.
- Reading $4211 now ends the IRQ. It stayed on, so a game using the V timer
  was stuck in its IRQ handler.
- Enabling NMI during VBlank fires it at once, as on the hardware; it was
  ignored.
- HDMA: repeat entries send new data on every line (they sent the first value
  over and over and then lost their place in the table), modes 2, 3, 5, 6 and
  7 use the right registers, and a channel enabled during VBlank starts at its
  own table on the next frame.
- DMA to and from the WRAM port ($2180) and the APU ports was dropped.
- `--window` crashed when a game switched to a hi-res mode.
- Writing past the end of sprite memory crashed the emulator; it now mirrors
  the high table, as the hardware does.
- The multiplier and divider ($4202-$4206, $4214-$4217) work; they always
  returned 0.
- Sprites: the high bit of X was inverted, so sprites placed normally were not
  drawn.
- Offset-per-tile (modes 2, 4 and 6): a column could show the wrong row of a
  tile when its neighbour used the same map cell with a different fine
  vertical scroll.
- Colour math kept only 5 bits through a lossy 5→8→5 round trip: every channel
  value 1-30 came out one lower. The compositor now stays in 5-bit channels
  until the final scale.
- The save/load slot submenu dropped the game to a black backdrop; the frame
  now stays visible behind the menu, like the pause menu.

### Changed

- Save states have a new version that includes the multiplier and divider.
  States from older versions still load; older versions refuse new ones.

### Added

- `cargo run --release --example bench`: a frame-time benchmark that needs no
  game ROM.
- Zip ROMs: `--rom game.zip` (and the `--ui` browser, which lists `.zip`) loads
  the `.sfc`/`.smc` inside a zip archive. Stored and deflated entries, CRC-32
  checked, built-in DEFLATE decoder (no crate), `MAX_ROM` 16 MiB guard. Same
  reader as eznes.
- `--ui`: a self-drawn launcher, ROM browser, pause menu, four save-state
  slots (each listed with its age), screenshots, and battery-save persistence;
  saves are named with the full ROM filename and id.
- Live stereo SNES audio in the UI on Linux and Windows (silent fallback).
- Hold **Tab** to fast-forward (up to 4×) or **R** to rewind with a bounded
  in-memory history; both mute audio while held.
- Remember the last folder and recent games in `ui.conf` (XDG on Linux,
  `%LOCALAPPDATA%` on Windows); recent games appear on the launcher and a
  vanished one is dropped quietly. An unreadable settings file is left alone.

## [0.1.0] - 2026-12-24

First release.

### Emulation

- **CPU:** the WDC 65816 in native and emulation mode, all 256 opcodes, with
  the exact bus-cycle order (dummy reads, the two halves of a 16-bit access,
  M/X width). Passes 10,240 SingleStepTests vectors, 0 failed.
- **PPU:** BG modes 0-7 (2/4/8-bpp tiles, 8x8 and 16x16, Mode 7 affine BG
  with EXTBG), all 128 sprites with the OBSEL sizes, the BG/OBJ priority
  chart, windows (layer and colour-math masking), colour math (add/subtract/
  half, COLDATA fixed colour), master brightness, offset-per-tile (modes
  2/4/6), true 512-pixel hi-res (modes 5/6 and pseudo-hires), and mid-scanline
  register writes landing on the right pixel.
- **SPC700:** the S-SMP sound CPU, all 256 opcodes, checked against 51,200
  SingleStepTests vectors, 0 failed (registers, RAM, exact bus-cycle trace).
- **APU:** 64K RAM, I/O ports $F0-$FF, the three timers, the DSP register
  file, the CPU ports ($2140-$2143) and the 64-byte IPL boot ROM, so games
  can upload and run their sound driver.
- **S-DSP:** 8 BRR voices with Gaussian interpolation, ADSR/GAIN envelopes,
  pitch modulation, noise and echo with the 8-tap FIR; one sample per 32
  SPC700 cycles (32,040 Hz, stereo).
- **Cartridge:** LoROM and HiROM, battery-backed SRAM, 512-byte copier header
  strip. A coprocessor chip (SA-1, SuperFX/GSU, DSP-1, S-DD1, SPC7110, CX4,
  OBC1, S-RTC, Super Game Boy, Satellaview) and ExHiROM are refused at load
  with a message naming the chip.
- **Machine:** general DMA and HDMA, VBlank NMI, H/V timer IRQ, joypad ports,
  HBlank flag.

### Headless

- Run a ROM for N frames and write the final frame as a PNG (optionally
  upscaled), the sound as a WAV and/or a save state. The same inputs give the
  same bytes.
- Save states (`--save-state` / `--load-state`): a versioned binary blob tied
  to the ROM id, covering CPU, PPU, APU, WRAM, DMA and SRAM.
- Frames are 256x224, or 512x224 in the hi-res modes; the PNG grows with it.

### Window (`--features window`)

- A nearest-neighbour minifb window with `--scale`, `--fps` and the keyboard
  as a SNES controller. No sound in the window yet; `--wav` writes it.

### Speed

- About 190 frames per second headless on one core (a synthetic LoROM test
  program), about 3.2 times real time.
