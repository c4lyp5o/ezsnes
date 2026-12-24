//! The Android side: the event loop, input translation, the window, sound
//! and the calls into `EzActivity` (Java) for the file picker and the dialog
//! that asks for a cheat code.

use std::time::Duration;

use android_activity::input::{Axis, InputEvent, KeyAction, Keycode, MotionAction, Source};
use android_activity::{AndroidApp, InputStatus, MainEvent, PollEvent, WindowManagerFlags};
use ndk::hardware_buffer_format::HardwareBufferFormat;
use ndk::native_window::NativeWindow;

use ezsnes::ui::audio::Sound;
use ezsnes::ui::fb::Framebuffer;

use crate::app::{App, Key, Picked, Request, Touch};

#[unsafe(no_mangle)]
fn android_main(android: AndroidApp) {
    android_logger::init_once(android_logger::Config::default().with_max_level(log::LevelFilter::Info).with_tag("ezsnes"));
    android.set_window_flags(WindowManagerFlags::KEEP_SCREEN_ON, WindowManagerFlags::empty());
    let files = android.internal_data_path().unwrap_or_else(|| "/data/local/tmp/ezsnes".into());

    let mut app: Option<App> = None;
    let mut window: Option<NativeWindow> = None;
    let mut screen = (0usize, 0usize);
    let mut resumed = false;
    let mut sound: Option<Sound> = None;
    // Sound that failed to open is tried again only after the next Resume.
    let mut sound_failed = false;
    let mut quit = false;
    // Android 13 and newer also hand Back to EzActivity's callback, which
    // `java::take_back` reads; the key event would make it count twice.
    let back_by_callback = android.config().sdk_version() >= 33;

    while !quit {
        // Flat out while a game runs (the pacer sleeps between frames);
        // otherwise wake a few times a second for the picker and toasts.
        let playing = resumed && window.is_some() && app.as_ref().is_some_and(App::playing);
        // While the game follows the screen, its next refresh ends the wait.
        let follows = app.as_ref().is_some_and(App::follows_screen);
        let timeout = Some(if playing && !follows { Duration::ZERO } else { Duration::from_millis(50) });
        vsync::want(playing);
        android.poll_events(timeout, |event| {
            let PollEvent::Main(main) = event else { return };
            match main {
                MainEvent::InitWindow { .. } => {
                    // A new window starts at its own size: set it up again.
                    window = android.native_window();
                    screen = (0, 0);
                }
                MainEvent::TerminateWindow { .. } => window = None,
                MainEvent::Resume { .. } => {
                    resumed = true;
                    sound_failed = false;
                    if let Some(a) = &mut app {
                        a.resume();
                    }
                }
                MainEvent::Pause => {
                    resumed = false;
                    sound = None;
                    if let Some(a) = &mut app {
                        a.suspend();
                    }
                }
                MainEvent::SaveState { .. } | MainEvent::Stop => {
                    if let Some(a) = &mut app {
                        a.suspend();
                    }
                }
                MainEvent::Destroy => quit = true,
                _ => {}
            }
        });
        if quit {
            break;
        }
        let Some(win) = &window else { continue };

        // The canvas follows the window (rotation, split screen).
        let now = (win.width().max(1) as usize, win.height().max(1) as usize);
        let canvas = App::canvas_for(now.0, now.1);
        let app = app.get_or_insert_with(|| App::new(files.clone(), canvas));
        if now != screen || canvas != app.canvas() {
            screen = now;
            log::info!("window {}x{}, canvas {}x{}", now.0, now.1, canvas.0, canvas.1);
            let _ = win.set_buffers_geometry(canvas.0 as i32, canvas.1 as i32, Some(HardwareBufferFormat::R8G8B8A8_UNORM));
            app.resize(canvas);
        }
        let to_canvas = (canvas.0 as f32 / screen.0 as f32, canvas.1 as f32 / screen.1 as f32);

        if let Ok(mut events) = android.input_events_iter() {
            while events.next(|e| input(app, e, to_canvas, back_by_callback)) {}
        }
        if java::take_back(&android) {
            if app.key(Key::Back, true) {
                app.key(Key::Back, false);
            } else {
                // Nothing to go back to: leave, as Back does elsewhere.
                java::finish(&android);
            }
        }
        if app.waiting_for_picker() && let Some(p) = java::take_picked(&android) {
            log::info!("picked: {p:?}");
            app.picked(p);
        }
        if app.waiting_for_cheat() && let Some(typed) = java::take_cheat(&android) {
            app.typed_cheat(typed);
        }
        for r in app.take_requests() {
            match r {
                Request::OpenPicker => java::open_picker(&android),
                Request::AskCheat { code, name } => java::ask_cheat(&android, &code, &name),
            }
        }
        if !resumed {
            continue;
        }

        // Sound follows the setting.
        if app.sound_on() && sound.is_none() && !sound_failed {
            match Sound::open() {
                Ok(s) => sound = Some(s),
                Err(e) => {
                    log::warn!("no sound: {e}");
                    sound_failed = true;
                }
            }
        } else if !app.sound_on() {
            sound = None;
        }

        if let Some(at) = vsync::take() {
            app.refreshed(at);
        }
        let new_picture = app.tick();
        let samples = app.take_samples();
        if let Some(s) = &sound
            && !samples.is_empty()
        {
            s.feed(&samples);
        }
        if app.playing() && app.follows_screen() && !new_picture {
            // A second copy of the last picture would only queue up.
            continue;
        }
        present(win, app.draw());
        app.wait();
    }
}

/// Copy the canvas into the window's buffer (RGBA bytes).
fn present(win: &NativeWindow, fb: &Framebuffer) {
    let Ok(mut buf) = win.lock(None) else { return };
    if buf.width() != fb.width() || buf.height() != fb.height() {
        // The new geometry has not reached this buffer yet; skip a frame.
        return;
    }
    let w = fb.width();
    let Some(lines) = buf.lines() else { return };
    for (line, src) in lines.zip(fb.as_u32_slice().chunks_exact(w)) {
        for (dst, &p) in line.as_chunks_mut::<4>().0.iter_mut().zip(src) {
            dst[0].write((p >> 16) as u8);
            dst[1].write((p >> 8) as u8);
            dst[2].write(p as u8);
            dst[3].write(0xff);
        }
    }
}

fn key_of(code: Keycode) -> Option<Key> {
    Some(match code {
        Keycode::DpadUp => Key::Up,
        Keycode::DpadDown => Key::Down,
        Keycode::DpadLeft => Key::Left,
        Keycode::DpadRight => Key::Right,
        Keycode::ButtonA | Keycode::DpadCenter | Keycode::Enter => Key::South,
        Keycode::ButtonB => Key::East,
        Keycode::ButtonX => Key::West,
        Keycode::ButtonY => Key::North,
        Keycode::ButtonStart => Key::Start,
        Keycode::ButtonSelect => Key::Select,
        Keycode::ButtonL1 => Key::L,
        Keycode::ButtonR1 => Key::R,
        Keycode::ButtonL2 | Keycode::ButtonR2 => Key::Speed,
        Keycode::Back | Keycode::Escape | Keycode::ButtonMode | Keycode::Menu => Key::Back,
        _ => return None,
    })
}

fn input(app: &mut App, event: &InputEvent, (sx, sy): (f32, f32), back_by_callback: bool) -> InputStatus {
    match event {
        InputEvent::KeyEvent(k) => {
            if back_by_callback && k.key_code() == Keycode::Back {
                return InputStatus::Handled;
            }
            let Some(key) = key_of(k.key_code()) else { return InputStatus::Unhandled };
            let down = match k.action() {
                KeyAction::Down => true,
                KeyAction::Up => false,
                _ => return InputStatus::Handled,
            };
            // Held keys repeat; only the first press counts.
            if down && k.repeat_count() > 0 {
                return InputStatus::Handled;
            }
            if app.key(key, down) { InputStatus::Handled } else { InputStatus::Unhandled }
        }
        InputEvent::MotionEvent(m) => {
            let source = m.source();
            if matches!(source, Source::Joystick | Source::Gamepad) {
                let p = m.pointer_at_index(0);
                let hat = (p.axis_value(Axis::HatX), p.axis_value(Axis::HatY));
                let stick = (p.axis_value(Axis::X), p.axis_value(Axis::Y));
                let pick = |h: f32, s: f32| if h.abs() > 0.5 { h } else { s };
                app.stick(pick(hat.0, stick.0), pick(hat.1, stick.1));
                return InputStatus::Handled;
            }
            let at = |i: usize| {
                let p = m.pointer_at_index(i);
                (p.pointer_id(), p.axis_value(Axis::X) * sx, p.axis_value(Axis::Y) * sy)
            };
            match m.action() {
                MotionAction::Down | MotionAction::PointerDown => {
                    let (id, x, y) = at(m.pointer_index());
                    app.touch(Touch::Down { id, x, y });
                }
                MotionAction::Up | MotionAction::PointerUp => {
                    let (id, x, y) = at(m.pointer_index());
                    app.touch(Touch::Up { id, x, y });
                }
                MotionAction::Move => {
                    for i in 0..m.pointer_count() {
                        let (id, x, y) = at(i);
                        app.touch(Touch::Move { id, x, y });
                    }
                }
                MotionAction::Cancel => app.touch(Touch::Cancel),
                _ => return InputStatus::Unhandled,
            }
            InputStatus::Handled
        }
        _ => InputStatus::Unhandled,
    }
}

/// When the screen refreshes, from Android's choreographer. It calls back on
/// this thread, from inside `poll_events`, which then returns.
mod vsync {
    use std::ffi::{c_long, c_void};
    use std::sync::atomic::{AtomicBool, AtomicI64, Ordering::Relaxed};

    /// The refresh not taken yet, 0 for none; whether the next one is asked
    /// for, and whether to go on asking.
    static AT: AtomicI64 = AtomicI64::new(0);
    static ASKED: AtomicBool = AtomicBool::new(false);
    static WANTED: AtomicBool = AtomicBool::new(false);

    unsafe extern "C" fn refreshed(at: c_long, _: *mut c_void) {
        AT.store(at, Relaxed);
        ASKED.store(false, Relaxed);
        // Ask again now: after a frame that took too long, the next refresh
        // would be gone, and half the frames with it.
        want(WANTED.load(Relaxed));
    }

    /// Whether to be told of every refresh.
    pub fn want(wanted: bool) {
        WANTED.store(wanted, Relaxed);
        if !wanted || ASKED.swap(true, Relaxed) {
            return;
        }
        // SAFETY: the main thread has a looper, which the choreographer
        // needs; the callback takes no data and lives for ever.
        unsafe {
            let choreographer = ndk_sys::AChoreographer_getInstance();
            if !choreographer.is_null() {
                ndk_sys::AChoreographer_postFrameCallback(choreographer, Some(refreshed), std::ptr::null_mut());
            }
        }
    }

    pub fn take() -> Option<i64> {
        Some(AT.swap(0, Relaxed)).filter(|&at| at != 0)
    }
}

/// Calls into `EzActivity`.
mod java {
    use super::*;
    use jni::JavaVM;
    use jni::objects::{JObject, JString};

    fn with_activity<R>(android: &AndroidApp, f: impl FnOnce(&mut jni::JNIEnv, &JObject) -> jni::errors::Result<R>) -> Option<R> {
        // SAFETY: both pointers come from android-activity and stay valid
        // for the life of the app; the activity is a global reference.
        let vm = unsafe { JavaVM::from_raw(android.vm_as_ptr().cast()) }.ok()?;
        let mut env = vm.attach_current_thread_permanently().ok()?;
        let activity = unsafe { JObject::from_raw(android.activity_as_ptr().cast()) };
        let result = f(&mut env, &activity);
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_describe();
            let _ = env.exception_clear();
        }
        match result {
            Ok(r) => Some(r),
            Err(e) => {
                log::warn!("java call failed: {e}");
                None
            }
        }
    }

    /// Whether Back was pressed (Android 13+ sends it here, not as a key).
    pub fn take_back(android: &AndroidApp) -> bool {
        with_activity(android, |env, a| env.call_method(a, "takeBack", "()Z", &[])?.z()).unwrap_or(false)
    }

    pub fn finish(android: &AndroidApp) {
        with_activity(android, |env, a| env.call_method(a, "finish", "()V", &[]).map(drop));
    }

    pub fn open_picker(android: &AndroidApp) {
        with_activity(android, |env, a| env.call_method(a, "openRom", "()V", &[]).map(drop));
    }

    pub fn ask_cheat(android: &AndroidApp, code: &str, name: &str) {
        with_activity(android, |env, a| {
            let (code, name) = (env.new_string(code)?, env.new_string(name)?);
            let types = "(Ljava/lang/String;Ljava/lang/String;)V";
            env.call_method(a, "askCheat", types, &[(&code).into(), (&name).into()]).map(drop)
        });
    }

    /// The code and name typed, `Some(None)` when cancelled, once it is done.
    pub fn take_cheat(android: &AndroidApp) -> Option<Option<(String, String)>> {
        with_activity(android, |env, a| {
            let v = env.call_method(a, "takeCheat", "()Ljava/lang/String;", &[])?.l()?;
            if v.is_null() {
                return Ok(None);
            }
            let s: String = env.get_string(&JString::from(v))?.into();
            Ok(Some(s.split_once('\n').map(|(code, name)| (code.to_string(), name.to_string()))))
        })
        .flatten()
    }

    /// The picker's answer once it has one.
    pub fn take_picked(android: &AndroidApp) -> Option<Picked> {
        with_activity(android, |env, a| {
            let v = env.call_method(a, "takePicked", "()Ljava/lang/String;", &[])?.l()?;
            if v.is_null() {
                return Ok(None);
            }
            let s: String = env.get_string(&JString::from(v))?.into();
            Ok(Some(match s.strip_prefix('!') {
                _ if s.is_empty() => Picked::Cancelled,
                Some(err) => Picked::Failed(err.to_string()),
                None => Picked::File(s.into()),
            }))
        })
        .flatten()
    }
}
