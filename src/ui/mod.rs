//! The user interface: a self-drawn launcher, ROM browser, pause menu and
//! status bar. The widgets and the font are ours, so the default build has no
//! GUI dependencies. Only `app` (the window loop) and `gamepad` need the
//! `window` feature; the Android app shares the rest.

pub mod audio;
pub mod config;
pub mod draw;
pub mod fb;
pub mod font;
pub mod pad;
pub mod widgets;

#[cfg(feature = "window")]
pub mod app;
#[cfg(feature = "window")]
pub mod gamepad;
