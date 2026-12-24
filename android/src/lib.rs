//! ezsnes on Android: the emulator with touch controls, gamepads and the
//! system file picker. The geometry and drawing are plain code, tested on
//! the desktop; the event loop and Java calls build only for Android.

mod layout;
mod overlay;
mod store;
pub mod app;
#[cfg(target_os = "android")]
mod platform;
