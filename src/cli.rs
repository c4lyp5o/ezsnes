//! Hand-rolled argument parser. Zero dependencies; every flag is documented here.

use std::path::PathBuf;

use crate::cheat::Cheats;
use crate::video::Filter;

pub const USAGE: &str = "\
ezsnes — Super Nintendo Entertainment System emulator written from scratch.

USAGE:
    ezsnes --rom <PATH> [OPTIONS]

OPTIONS:
    --rom <PATH>        SNES ROM image (.sfc/.smc, or a .zip holding one)
    --frames <N>        Frames to emulate (default 60; 0 = until a stop key)
    --dump <PATH>       Write the final frame as an RGB PNG
    --dump-scale <N>    Upscale the --dump picture 1-8 times (default 1)
    --filter <NAME>     Picture filter: nearest, scale2x, xbr, fsr, crt or ntsc
                        (for --window, and --dump with --dump-scale)
    --ui                Open the launcher (requires a --features window build).
                        A window build with no arguments opens it too.
    --window            Open a window (requires a --features window build)
    --scale <N>         Window integer scale, 1-8 (default 2)
    --fps <N>           Frame-rate cap; 60.0988 is the SNES's real speed and 0
                        is no cap (default: no cap headless, real speed with
                        --window)
    --wav <PATH>        Write captured APU audio as stereo 32,040 Hz WAV
    --save-state <PATH>  Write a save state after the last frame
    --load-state <PATH>  Load a save state before running (ROM must match)
    --save-ram <PATH>   Write the battery save (SRAM) after the last frame
    --load-ram <PATH>   Load a battery save before reset
    --cheat <CODE>      Use a cheat code, 7E0DBE63 (Action Replay, GameShark)
                        or DD62-6D61 (Game Genie). Can be given again
    --quiet             Suppress progress output
    --version, -V       Print the version
    --help, -h          Show this help
";

#[derive(Clone, Debug)]
pub struct Options {
    pub rom: Option<PathBuf>,
    pub frames: u64,
    pub dump: Option<PathBuf>,
    pub dump_scale: usize,
    pub window: bool,
    pub ui: bool,
    pub scale: u32,
    pub quiet: bool,
    pub fps: Option<f64>,
    pub save_state: Option<PathBuf>,
    pub load_state: Option<PathBuf>,
    pub wav: Option<PathBuf>,
    pub save_ram: Option<PathBuf>,
    pub load_ram: Option<PathBuf>,
    pub filter: Filter,
    pub cheats: Cheats,
}

impl Options {
    pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Self, String> {
        let mut rom = None;
        let mut frames = 60u64;
        let mut dump = None;
        let mut dump_scale = 1usize;
        let mut window = false;
        let mut ui = false;
        let mut scale = 2u32;
        let mut quiet = false;
        let mut fps = None;
        let mut save_state = None;
        let mut load_state = None;
        let mut wav = None;
        let mut save_ram = None;
        let mut load_ram = None;
        let mut filter = Filter::Nearest;
        let mut cheats = Cheats::default();

        let mut it = args.into_iter().peekable();
        while let Some(a) = it.next() {
            match a.as_str() {
                "--rom" => rom = Some(PathBuf::from(next(&mut it, "--rom")?)),
                "--frames" => {
                    frames = next(&mut it, "--frames")?
                        .parse()
                        .map_err(|_| "--frames needs a number".to_string())?
                }
                "--dump" => dump = Some(PathBuf::from(next(&mut it, "--dump")?)),
                "--dump-scale" => {
                    dump_scale = next(&mut it, "--dump-scale")?
                        .parse()
                        .map_err(|_| "--dump-scale needs a number".to_string())?
                }
                "--window" => window = true,
                "--ui" => ui = true,
                "--scale" => {
                    scale = next(&mut it, "--scale")?
                        .parse()
                        .map_err(|_| "--scale needs a number".to_string())?;
                    if !(1..=8).contains(&scale) {
                        return Err("--scale must be between 1 and 8".into());
                    }
                }
                "--fps" => {
                    fps = Some(
                        next(&mut it, "--fps")?
                            .parse()
                            .map_err(|_| "--fps needs a number".to_string())?,
                    )
                }
                "--save-state" => save_state = Some(PathBuf::from(next(&mut it, "--save-state")?)),
                "--load-state" => load_state = Some(PathBuf::from(next(&mut it, "--load-state")?)),
                "--wav" => wav = Some(PathBuf::from(next(&mut it, "--wav")?)),
                "--save-ram" => save_ram = Some(PathBuf::from(next(&mut it, "--save-ram")?)),
                "--load-ram" => load_ram = Some(PathBuf::from(next(&mut it, "--load-ram")?)),
                "--filter" => {
                    let name = next(&mut it, "--filter")?;
                    filter = Filter::from_name(&name).ok_or_else(|| {
                        format!("unknown filter {name}; use nearest, scale2x, xbr, fsr, crt or ntsc")
                    })?
                }
                "--cheat" => {
                    let code = next(&mut it, "--cheat")?;
                    cheats.add(&code, "").map_err(|e| format!("--cheat {code}: {e}"))?
                }
                "--quiet" => quiet = true,
                "--version" | "-V" => {
                    println!("ezsnes {}", env!("CARGO_PKG_VERSION"));
                    std::process::exit(0);
                }
                "--help" | "-h" => {
                    println!("{USAGE}");
                    std::process::exit(0);
                }
                other => return Err(format!("unknown option: {other}")),
            }
        }
        Ok(Options { rom, frames, dump, dump_scale, window, ui, scale, quiet, fps, save_state, load_state, wav, save_ram, load_ram, filter, cheats })
    }
}

fn next(it: &mut std::iter::Peekable<impl Iterator<Item = String>>, flag: &str) -> Result<String, String> {
    it.next().ok_or_else(|| format!("{flag} needs a value"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(line: &str) -> Result<Options, String> {
        Options::parse(line.split_whitespace().map(String::from))
    }

    #[test]
    fn filters_and_battery_files_are_options() {
        let o = parse("--rom a.sfc --filter xbr --load-ram in.sav --save-ram out.sav").unwrap();
        assert_eq!(o.filter, Filter::Xbr);
        assert_eq!((o.load_ram, o.save_ram), (Some("in.sav".into()), Some("out.sav".into())));
        let o = parse("--cheat 7E0DBE63 --cheat C222-D4DD").unwrap();
        assert_eq!(o.cheats.codes().len(), 2);
        assert!(parse("--cheat 7E0DBE").unwrap_err().contains("Not a code"));
        assert!(parse("--filter hq9x").unwrap_err().contains("unknown filter hq9x"));
    }

    #[test]
    fn window_scales_are_limited() {
        assert!(parse("--scale 8").is_ok());
        assert!(parse("--scale 0").is_err() && parse("--scale 9").is_err());
    }
}
