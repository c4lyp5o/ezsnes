//! ezsnes: Super Nintendo emulator CLI.

use ezsnes::cli::Options;
use ezsnes::frame::Frame;
use ezsnes::machine::Machine;
use ezsnes::cartridge::Cartridge;

fn main() {
    let code = match run() {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("ezsnes: {e}");
            1
        }
    };
    std::process::exit(code);
}

fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // A window build with no arguments (a double-click) opens the launcher.
    let bare = args.is_empty() && cfg!(feature = "window");
    let opts = Options::parse(args)?;
    if opts.ui || bare {
        #[cfg(all(windows, feature = "window"))]
        hide_own_console();
        #[cfg(feature = "window")]
        return ezsnes::ui::app::run(opts.rom.as_deref());
        #[cfg(not(feature = "window"))]
        return Err("this build has no window support; rebuild with `--features window`".into());
    }
    let rom = match &opts.rom {
        Some(p) => p.clone(),
        None => return Err("no ROM given (--rom <PATH>)".to_string()),
    };
    let bytes = ezsnes::romzip::read(&rom)?;
    let mut cart = Cartridge::from_sfc(&bytes)?;
    if let Some(path) = &opts.load_ram {
        cart.load_battery(path)?;
    }

    if !opts.quiet {
        eprintln!(
            "ezsnes: {} ({}, {} KB{}, {} byte SRAM)",
            rom.display(),
            cart.mapping_name(),
            cart.rom.len() / 1024,
            if cart.battery { ", battery" } else { "" },
            cart.sram.len()
        );
    }

    let mut machine = Machine::new(cart);
    machine.set_cheats(&opts.cheats.codes());
    machine.reset();

    if let Some(path) = &opts.load_state {
        let data = std::fs::read(path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        machine.load(&data)?;
        if !opts.quiet {
            eprintln!("ezsnes: loaded state {}", path.display());
        }
    }

    if opts.window {
        let fps = opts.fps.unwrap_or(ezsnes::pace::SNES_FPS);
        ezsnes::present::run_window(&mut machine, opts.frames, opts.scale, fps, opts.filter)?;
        if let Some(path) = &opts.save_ram {
            machine.cart.save_battery(path)?;
        }
        return Ok(());
    }

    let frames = if opts.frames == 0 { 1 } else { opts.frames };
    for _ in 0..frames {
        machine.run_frame();
        if opts.wav.is_none() {
            // Keep the sample buffer from growing without bound when nobody
            // asked for audio.
            machine.apu.dsp.samples.clear();
        }
    }

    if let Some(path) = &opts.wav {
        let samples = machine.apu.drain_samples();
        write_wav(path, &samples)?;
        if !opts.quiet {
            eprintln!("ezsnes: wrote {} ({} samples)", path.display(), samples.len() / 2);
        }
    }

    if let Some(path) = &opts.dump {
        let frame = Frame::from_pixels(
            machine.frame_packed(),
            machine.frame_width(),
            machine.frame_count,
        );
        frame.write_filtered_png(path, opts.dump_scale, opts.filter)?;
        if !opts.quiet {
            eprintln!("ezsnes: wrote {}", path.display());
        }
    }

    if let Some(path) = &opts.save_ram {
        machine.cart.save_battery(path)?;
    }

    if let Some(path) = &opts.save_state {
        let state = machine.save();
        std::fs::write(path, &state)
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        if !opts.quiet {
            eprintln!("ezsnes: wrote state {} ({} bytes)", path.display(), state.len());
        }
    }

    if !opts.quiet {
        eprintln!("ezsnes: {} frame(s) emulated at {:.2} fps equivalent", machine.frame_count, ezsnes::pace::SNES_FPS);
    }
    Ok(())
}

/// Write interleaved stereo i16 samples as a 32,040 Hz PCM WAV.
fn write_wav(path: &std::path::Path, samples: &[i16]) -> Result<(), String> {
    const RATE: u32 = ezsnes::dsp::SAMPLE_RATE;
    let data_len = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&2u16.to_le_bytes()); // stereo
    out.extend_from_slice(&RATE.to_le_bytes());
    out.extend_from_slice(&(RATE * 4).to_le_bytes()); // byte rate
    out.extend_from_slice(&4u16.to_le_bytes()); // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for &s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    std::fs::write(path, out).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// Started by a double-click, Windows gives ezsnes a console window of its
/// own behind the game; close it. Started from a terminal, the console is
/// shared and stays.
#[cfg(all(windows, feature = "window"))]
fn hide_own_console() {
    unsafe extern "system" {
        fn GetConsoleProcessList(list: *mut u32, count: u32) -> u32;
        fn FreeConsole() -> i32;
    }
    let mut ids = [0u32; 2];
    // SAFETY: plain kernel32 calls; the buffer holds `count` entries.
    unsafe {
        if GetConsoleProcessList(ids.as_mut_ptr(), ids.len() as u32) == 1 {
            FreeConsole();
        }
    }
}
