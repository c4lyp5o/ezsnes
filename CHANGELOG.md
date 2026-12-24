# Changelog

## [Unreleased]

## [0.1.0] - 2026-12-25

First release: a Super Nintendo emulator for Windows, Linux, macOS and Android,
written from scratch.

### Games

- Plain LoROM, HiROM and ExHiROM cartridges, and those with an SA-1 (Super
  Mario RPG), SuperFX (Star Fox, Yoshi's Island), DSP-1 (Super Mario Kart,
  Pilotwings), CX4 (Mega Man X2 and X3) or S-DD1 chip (Star Ocean, Street
  Fighter Alpha 2). A game with another extra chip is refused, with a message
  that names the chip.
- `.sfc` and `.smc` files, or a `.zip` with one inside.
- 17 games were tried, for a few minutes each.
  [DEVELOPER.md](https://github.com/c4lyp5o/ezsnes/blob/master/DEVELOPER.md#accuracy)
  lists them.

### Play

- **Computers:** a launcher with your recent games, a file browser, and menus
  that take the keyboard, the mouse or a gamepad.
- **Android** (8.0 or newer): touch controls, gamepads, and the game carries on
  where you left off. The picture follows the screen at 60 or 120 Hz, so
  scrolling stays even.
- Gamepads work without setup on Windows, Linux and Android.
- In-game saves are written within seconds. Save states freeze a game at any
  moment: four slots a game on computers, one on Android.
- Cheats: Pro Action Replay, GameShark and Game Genie codes, with a list for
  each game.
- Speed x2, x4 and x8. On computers, hold Tab for full speed and R to rewind up
  to 15 seconds.
- Picture filters: Scale2x, xBR, FSR 1, CRT and NTSC composite.
- Screenshots on computers.

### Accuracy

- Both processors pass their SingleStepTests vectors: 10,240 cases for the
  65816 and 51,200 for the SPC700, 0 failed.
- The sound chip gives the same samples as ares, on a minute each of 17 games.
- All background modes, sprites, windows, colour math, mosaic, hi-res and
  interlace.

### Command line

- Run a game without a window and write its picture (PNG), sound (WAV), in-game
  save or save state. The same inputs give the same bytes. `ezsnes --help` lists
  every option.

### Not there yet

- No sound and no gamepads on macOS.
- European (PAL) games run at the American speed, too fast.
- The DSP-2, DSP-3, DSP-4, SPC7110, OBC1 and S-RTC chips.
- The timing within a line is not exact to the dot, which a few effects need.
