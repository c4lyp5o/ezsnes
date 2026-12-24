# ezsnes

ezsnes plays Super Nintendo (SNES) games on your computer or Android phone.
It is one small program with nothing else to install. You bring the games:
ezsnes does not come with any.

[![CI](https://github.com/c4lyp5o/ezsnes/actions/workflows/ci.yml/badge.svg)](https://github.com/c4lyp5o/ezsnes/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

## What it does

- **Runs plain SNES cartridges, and those with an SA-1, SuperFX, DSP-1, CX4 or
  S-DD1 chip**, such as Super Mario RPG, Star Fox, Super Mario Kart, Mega Man X2
  and Street Fighter Alpha 2. Games with another extra chip on the cartridge do
  not run yet. See [which games run](DEVELOPER.md#which-games-run).
- **Speeds games up.** Fast-forward at 2, 4 or 8 times normal speed, for the
  slow parts.
- **Keeps your progress.** In-game saves are kept as you play. Save states
  freeze the game at any moment, and Android carries on where you left off.
- **Cheats.** Takes Action Replay, GameShark and Game Genie codes.
- **Rewinds.** Hold a key to go back up to 15 seconds (on a computer).
- **Picture filters.** Sharp pixels, smoothed pixel art (Scale2x, xBR), AMD
  FSR 1, an old TV (CRT) or a composite cable (NTSC).
- **Keyboard, mouse, gamepad or touch.** Xbox, PlayStation, Switch Pro and
  8BitDo pads work without setup (not on macOS yet).

## Quick start

### What you need

- A computer with Windows 10 or 11, Linux from 2022 or newer (such as Ubuntu
  22.04 or Debian 12), or macOS 11 or newer; or an
  Android phone with Android 8.0 or newer.
- A game: a ROM file (`.sfc` or `.smc`, or a `.zip` with one inside) of a game
  you own.

### 1. Get ezsnes

Pick one:

- **[Windows](#windows)**
- **[Linux](#linux)**
- **[macOS](#macos)**
- **[Android](#android)**

#### Windows

1. Open the [latest release](https://github.com/c4lyp5o/ezsnes/releases/latest).
2. Download `ezsnes-vX.Y.Z-windows-x86_64.zip`.
3. Right-click the zip, choose **Extract All**, then **Extract**.
4. Open the new folder and double-click `ezsnes.exe`.

Windows may say *Windows protected your PC*, because ezsnes is not signed by
Microsoft. Click **More info**, then **Run anyway**.

#### Linux

This gets the latest release for your PC, checks it and starts it:

```bash
VER=$(curl -fsSLI -o /dev/null -w '%{url_effective}' https://github.com/c4lyp5o/ezsnes/releases/latest | sed 's|.*/v||')
NAME=ezsnes-v${VER}-linux-$(uname -m | sed 's/aarch64/arm64/')
curl -fsSLO https://github.com/c4lyp5o/ezsnes/releases/download/v$VER/$NAME.tar.gz
curl -fsSLO https://github.com/c4lyp5o/ezsnes/releases/download/v$VER/SHA256SUMS
grep " $NAME.tar.gz\$" SHA256SUMS | sha256sum -c
tar xzf $NAME.tar.gz
./$NAME/ezsnes
```

You should see `ezsnes-v….tar.gz: OK`, then the ezsnes window.

Sound plays through your desktop's own player (`pacat`, `pw-cat` or `aplay`),
which most desktops already have.

#### macOS

This gets the latest release for your Mac, checks it and starts it:

```bash
VER=$(curl -fsSLI -o /dev/null -w '%{url_effective}' https://github.com/c4lyp5o/ezsnes/releases/latest | sed 's|.*/v||')
NAME=ezsnes-v${VER}-macos-$(uname -m)
curl -fsSLO https://github.com/c4lyp5o/ezsnes/releases/download/v$VER/$NAME.tar.gz
curl -fsSLO https://github.com/c4lyp5o/ezsnes/releases/download/v$VER/SHA256SUMS
grep " $NAME.tar.gz\$" SHA256SUMS | shasum -a 256 -c
tar xzf $NAME.tar.gz
./$NAME/ezsnes
```

You should see `ezsnes-v….tar.gz: OK`, then the ezsnes window. On macOS, ezsnes
has no sound and takes no gamepads for now.

#### Android

1. On your phone, open the
   [latest release](https://github.com/c4lyp5o/ezsnes/releases/latest).
2. Tap `ezsnes-vX.Y.Z-android.apk` to download it.
3. Open the download. If Android asks, allow your browser to install apps.
4. Tap **Install**, then **Open**.

### 2. Start a game

On a computer:

1. Click **Choose a game...**.
2. Go to the folder with your games: **Enter** opens a folder, **Backspace**
   goes up one.
3. Choose a `.sfc`, `.smc` or `.zip` file.

On Android:

1. Tap **+ Add a game...**.
2. Pick a `.sfc`, `.smc` or `.zip` file from your phone.

You should see the game's title screen. ezsnes remembers the game, so next
time it is in the list.

Not working? See [Not working?](#not-working)

## Play

### On a computer

| Key | Does |
| --- | --- |
| Arrows | D-pad |
| Z / A | B / A |
| X / S | Y / X |
| Q / W | L / R |
| Enter | Start |
| Right Shift or Backspace | Select |
| F | Speed: normal, x2, x4, x8 |
| Tab (hold) | Fast-forward, as fast as your computer goes |
| R (hold) | Rewind, up to 15 seconds |
| F5 / F9 | Quick save / quick load |
| F2 | Next picture filter |
| F12 | Screenshot |
| Esc or P | Menu |

Menus take the arrows, Enter and Esc, or the mouse. **Controls** in the menu
lists every key.

A gamepad works without setup. The D-pad or left stick moves. The four face
buttons sit where they do on a SNES pad: B at the bottom, A on the right, Y on
the left, X at the top. LB and RB are L and R. Hold the left trigger to rewind
and the right one to fast-forward. **Back + Start** opens the menu.

### On Android

- **D-pad, A, B, X, Y, L and R** play the game. Touch between two of the round
  buttons to press both.
- **START** and **SELECT** are the console's own buttons.
- **>>** speeds the game up. Tap it again for x4, x8 and back to normal.
- **MENU**, or your phone's Back gesture, pauses the game.

A Bluetooth or USB gamepad works too, and the touch buttons hide while you use
it. Its triggers step the speed.

The first game you start shows **How to play**. It is in the menu if you want
it again.

## Speed up a game

Fast-forward makes the slow parts quick: walking, grinding, long intros.

1. Press **F** on a computer, or tap **>>** on Android.
2. Press or tap again to go from x2 to x4, then x8, then back to normal.

You should see the speed in the status bar (computer) or on the button
(Android). Sound is off while the game runs fast, and comes back at normal
speed. Each game starts at normal speed.

## Save your progress

- **In-game saves.** Games that save on the cartridge save as they did on the
  console. ezsnes writes the save within a few seconds.
- **Save states** freeze the whole game at one moment. Open the menu and
  choose **Save state**. **Load state** goes back to it. A computer has four
  slots per game; F5 and F9 use slot 1. Android has one per game.
- **Leaving Android keeps your place.** Next time, the game starts where you
  were.

## Use cheat codes

ezsnes takes Pro Action Replay codes (`7E0DBE63`, the format GameShark uses
too) and Game Genie codes (`DD62-6D61`). Look for codes for your exact game: a
Japanese or European version often needs other ones.

1. Open the menu and choose **Cheats**, then **Add a code...**.
2. Type the code. On Android you can paste it. If a cheat has several codes,
   put a `+` between them.
3. Give it a name if you like. On a computer, type it after the code:
   `7E0DBE62 Always 99 lives`.
4. Press **Enter**, or tap **Add**.

You should see it in the list with an `[x]`: it is on. Choose it to switch it
off or on. **Remove a code...** deletes one. Each game keeps its own list.

A cheat can break a game, or end up in its save. Save a state first. If the game
misbehaves, switch the cheat off and load that state.

## Change the picture

Open the menu and choose **Filter**, or press **F2** on a computer.

| Filter | Looks like |
| --- | --- |
| Sharp pixels | The game as drawn: square pixels. The default. |
| Scale2x | Rounder diagonals, still sharp. |
| xBR smooth | Smooth curves with clean edges. The best fit for pixel art. |
| FSR 1 (AMD) | AMD FidelityFX Super Resolution 1. Soft on pixel art. |
| CRT | An old TV: scanlines and a slight glow. |
| NTSC composite | A composite cable: softer edges with colour fringes. |

On a computer, filters look best at **Window size** 1024x896 or larger.

## Where your files are

On a computer, everything a game makes is next to its ROM. `<rom>` is the
ROM's full file name and `<id>` a number made from its contents, so two games
never share saves.

| File | Where |
| --- | --- |
| In-game saves | `<rom>.ezsnes-<id>.battery` |
| Save states | `<rom>.ezsnes-<id>.slot1` to `slot4` |
| Cheats | `<rom>.ezsnes-<id>.cheats`, a text file with one cheat per line |
| Screenshots | `<rom>.ezsnes-<id>.screenshot-0.png` and up |
| Settings | `%LOCALAPPDATA%\ezsnes\ui.conf` on Windows, `~/.config/ezsnes/ui.conf` on Linux and macOS |

Android keeps your games and saves inside the app. Uninstalling ezsnes deletes
them.

## Not working?

| You see | Do this |
| --- | --- |
| *Windows protected your PC* | Click **More info**, then **Run anyway**. ezsnes is not signed by Microsoft. |
| macOS says ezsnes *cannot be opened* | You downloaded it with a browser. Run `xattr -d com.apple.quarantine ezsnes` in the ezsnes folder, or use the commands in [macOS](#macos). |
| `cartridge uses a … coprocessor chip, which is not supported` | The game has an extra chip on its cartridge that ezsnes cannot run yet (DSP-2, SPC7110, S-RTC and others). See [which games run](DEVELOPER.md#which-games-run). |
| `ExHiROM image is cut short: it must be over 4 MiB` | Part of the file is missing. Get a clean copy. |
| `ROM image too small to hold the interrupt vectors` | The file is not a SNES ROM, or it is damaged. Get a clean copy. |
| `not a SNES ROM` | The file is something else, or it is damaged. Get a clean copy of the game. |
| `zip: no .sfc or .smc file inside` | The zip has no SNES game. Check what is in it. |
| `zip: the ROM inside is damaged (CRC mismatch)` | The zip is damaged. Copy it again. |
| *Not a ROM this can run* (Android) | The same as the rows above. ezsnes does not keep the file. |
| `state belongs to a different ROM` | A save state only loads into the game it was saved from. |
| *No sound: none of pacat, pw-cat, aplay works here* (Linux) | Install your desktop's sound tools, for example `sudo apt install pulseaudio-utils`. |
| *Not a code* | A code has eight digits from 0-9 and A-F, or four, a dash and four. Check for an O in place of a 0. |
| A cheat does nothing | The code is for another version of the game, or it only counts from the start: choose **Reset game**. |
| *Save RAM not written* | ezsnes cannot write next to the ROM. Move the game to a folder you can write to. |
| Android: *App not installed* | An older ezsnes signed with another key is on the phone. Uninstall it first. This deletes its saves. |
| The game runs slowly | Choose **Sharp pixels**, or a smaller **Window size**. |

Still stuck? [Open an issue](https://github.com/c4lyp5o/ezsnes/issues) with
the message you see.

## How it works

ezsnes is written from scratch in Rust: the console's processor, its picture
and sound chips, and its own menus. [DEVELOPER.md](DEVELOPER.md) covers
building from source, the command line, how the parts fit together and how
accurate ezsnes is.

## Licence

MIT. See [LICENSE](LICENSE). Parts are ports of ares code, and the FSR 1 and
xBR filters are ports of MIT-licensed code; their notices are in
[THIRD_PARTY.md](THIRD_PARTY.md), and those of the Rust libraries inside in
[THIRD_PARTY_CRATES.txt](THIRD_PARTY_CRATES.txt).
