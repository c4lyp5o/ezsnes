# AGENTS.md

Guidance for AI coding agents working on ezsnes, one of the ez* apps. Humans:
[DEVELOPER.md](DEVELOPER.md) has the same commands with more context.

## Ground rules

1. **No commits, pushes, PRs, tags, releases or deploys without the owner's explicit OK.** Patch, test, report.
2. **Never print, log or commit secrets.** No keys, passwords or tokens in code, fixtures, logs or commit messages.
3. **Never report a check as passing unless you ran it.** Quote the real output; a skipped check is not a pass.
4. **Never commit a game ROM**, or a picture, sound or save state made from one. Tests build their own tiny ROM images.
5. **Prove a regression test catches the bug.** Undo the fix, watch the test fail, restore it.

## Branches and releases

- `development` is the integration branch; `master` is released code. Branch from `development` (`feat/…`, `fix/…`, `chore/…`). There is no `main`, `dev` or `staging`.
- Conventional Commits (`fix(ppu): …`) with a body that says why. User-visible changes get a line under `## [Unreleased]` in `CHANGELOG.md`.
- Release (only with the owner's OK): the steps in [DEVELOPER.md](DEVELOPER.md#release). The version lives in `Cargo.toml`.

## This repo

- Rust, edition 2024. `src/` is one crate (library and `ezsnes` program). Module per hardware block; only `machine` connects them. `android/` is the Android app, its own workspace; `android/keystore.properties` and `*.jks` are git-ignored and stay that way.
- The gate, before every commit:

  ```bash
  cargo test && cargo test --features window
  cargo clippy --all-targets -- -D warnings && cargo clippy --all-targets --features window -- -D warnings
  (cd android && cargo test && cargo clippy --all-targets -- -D warnings && cargo clippy --target aarch64-linux-android -- -D warnings)
  ```

- The default build is headless with no GUI dependencies; the window is behind `--features window`. Keep it that way.
- SA-1 (`src/sa1.rs`), SuperFX (`src/superfx.rs`), DSP-1 (`src/dsp1.rs`), CX4 (`src/cx4.rs`) and S-DD1 (`src/sdd1.rs`) cartridges run, and ExHiROM. A cartridge with any other coprocessor chip (DSP-2/3/4, SPC7110, OBC1, S-RTC) is refused at load with a message naming the chip; never run it with the wrong banks.
- Timing is scanline-driven, not dot-exact. Mid-line register writes are quantised to the CPU cycle that made them. Dot-exact PPU timing is a deliberate, open decision; don't change the model without the owner.
- CPU accuracy changes must keep the SingleStepTests vectors at 0 failed (65816: 10,240 cases; SPC700: 51,200 cases) and the save-state round trip byte-identical.
- The app is named `ezsnes`, lowercase, in UI and docs.
- Docs follow the ez writing style: talk to "you", task-titled sections, numbered steps that start with a verb, "You should see …", troubleshooting as a table. `README.md` is for players; build, internals and measurements go in `DEVELOPER.md`.
