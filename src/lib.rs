//! ezsnes — a Super Nintendo Entertainment System emulator written from scratch.
//!
//! The crate is split into hardware blocks. The binary is a thin CLI over
//! [`machine::Machine`].

pub mod apu;
pub mod cartridge;
pub mod cheat;
pub mod cli;
pub mod cx4;
pub mod dsp;
pub mod dsp1;
pub mod frame;
pub mod cpu;
pub mod decode;
pub mod machine;
pub mod pace;
pub mod ppu;
pub mod present;
pub mod rewind;
pub mod romzip;
pub mod sa1;
pub mod sdd1;
pub mod spc700;
pub mod state;
pub mod superfx;

pub mod ui;
pub mod video;
