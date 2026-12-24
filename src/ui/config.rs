//! UI settings for the launcher, in `ui.conf` in [`dir`]: plain `key=value`
//! lines (one `recent` line per game, newest first). Unknown keys
//! are kept as they are; a missing file gives the defaults, and a file that
//! exists but cannot be read is never overwritten. Saves, save states and
//! screenshots stay beside the ROM; this file only remembers where you were
//! and what you played.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::video::Filter;

/// How many recent games are remembered.
pub const RECENT: usize = 5;

/// The caps the pause menu cycles through, in order.
pub const FPS_CAPS: [u32; 5] = [60, 120, 240, 0, 30];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    /// Where the file browser starts.
    pub last_dir: Option<PathBuf>,
    /// Games loaded lately, newest first (at most [`RECENT`]).
    pub recent: Vec<PathBuf>,
    /// Window scale: 1, 2, 4 or 8.
    pub scale: u32,
    /// Show the status bar while running.
    pub status: bool,
    pub sound: bool,
    /// Frame-rate cap: one of [`FPS_CAPS`]; 60 is the SNES's real speed and
    /// 0 is no cap.
    pub fps_cap: u32,
    /// How the picture is upscaled.
    pub filter: Filter,
    /// Lines this version does not understand, kept verbatim for the next save.
    keep: Vec<String>,
    /// False when the file exists but could not be read: saving then refuses
    /// rather than replace a file it never understood.
    read_ok: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            last_dir: None,
            recent: Vec::new(),
            scale: 1,
            status: true,
            sound: true,
            fps_cap: 60,
            filter: Filter::Nearest,
            keep: Vec::new(),
            read_ok: true,
        }
    }
}

/// Where `ui.conf` lives: `%LOCALAPPDATA%\ezsnes` on Windows (falling back to
/// `%USERPROFILE%\AppData\Local\ezsnes`), `$XDG_CONFIG_HOME/ezsnes` or
/// `~/.config/ezsnes` elsewhere, and `./ezsnes` when nothing is set.
pub fn dir() -> PathBuf {
    dir_from(cfg!(windows), |name| std::env::var_os(name))
}

fn dir_from(windows: bool, var: impl Fn(&str) -> Option<OsString>) -> PathBuf {
    // An empty variable counts as unset (XDG base directory rules).
    let path = |name: &str| var(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let base = if windows {
        path("LOCALAPPDATA").or_else(|| Some(path("USERPROFILE")?.join("AppData").join("Local")))
    } else {
        path("XDG_CONFIG_HOME").or_else(|| Some(path("HOME")?.join(".config")))
    };
    base.unwrap_or_else(|| PathBuf::from(".")).join("ezsnes")
}

/// Write a file, making its folder if need be, so that a crash or a full disk
/// part-way leaves the old file whole: the new bytes go beside it under a
/// temporary name and take its name only once they are on the disk.
pub fn write_file(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(dir) = path.parent()
        && !dir.as_os_str().is_empty()
    {
        std::fs::create_dir_all(dir)?;
    }
    for i in 0u64.. {
        let mut name = path.as_os_str().to_os_string();
        name.push(format!(".tmp-{}-{i}", std::process::id()));
        let temp = PathBuf::from(name);
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&temp) {
            Ok(mut f) => {
                let result = f
                    .write_all(data)
                    .and_then(|_| f.sync_all())
                    .and_then(|_| std::fs::rename(&temp, path));
                if result.is_err() {
                    let _ = std::fs::remove_file(&temp);
                }
                return result;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

impl Config {
    pub fn parse(text: &str) -> Self {
        let mut c = Self::default();
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let (k, v) = (k.trim(), v.trim());
            let path = || (!v.is_empty()).then(|| PathBuf::from(v));
            match k {
                "last_dir" => c.last_dir = path(),
                "scale" => {
                    if let Ok(s @ (1 | 2 | 4 | 8)) = v.parse() {
                        c.scale = s;
                    }
                }
                "status" => c.status = v != "0",
                "sound" => c.sound = v != "0",
                "frame_cap" => {
                    if let Some(n) = v.parse().ok().filter(|n| FPS_CAPS.contains(n)) {
                        c.fps_cap = n;
                    }
                }
                "filter" => c.filter = Filter::from_name(v).unwrap_or(c.filter),
                "recent" => {
                    if let Some(p) = path()
                        && c.recent.len() < RECENT
                        && !c.recent.contains(&p)
                    {
                        c.recent.push(p);
                    }
                }
                // A key from a newer version or a hand edit: keep it for the next save.
                _ => c.keep.push(line.to_string()),
            }
        }
        c
    }

    pub fn serialize(&self) -> String {
        let dir = self
            .last_dir
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        let mut text = format!(
            "# ezsnes UI settings\nlast_dir={dir}\nscale={}\nstatus={}\nsound={}\nframe_cap={}\nfilter={}\n",
            self.scale,
            u8::from(self.status),
            u8::from(self.sound),
            self.fps_cap,
            self.filter.name()
        );
        for r in &self.recent {
            text.push_str(&format!("recent={}\n", r.display()));
        }
        for line in &self.keep {
            text.push_str(line);
            text.push('\n');
        }
        text
    }

    /// The cap as frames per second for [`crate::pace::Pacer`] (0 = none).
    pub fn fps(&self) -> f64 {
        match self.fps_cap {
            60 => crate::pace::SNES_FPS,
            n => n as f64,
        }
    }

    pub fn next_fps_cap(&self) -> u32 {
        let i = FPS_CAPS.iter().position(|&c| c == self.fps_cap).unwrap_or(0);
        FPS_CAPS[(i + 1) % FPS_CAPS.len()]
    }

    /// Put `rom` at the front of the recent list, once, and keep at most
    /// [`RECENT`] entries.
    pub fn remember(&mut self, rom: &Path) {
        self.recent.retain(|r| r != rom);
        self.recent.insert(0, rom.to_path_buf());
        self.recent.truncate(RECENT);
    }

    /// False when the existing settings file could not be read, so saving
    /// will refuse to replace it.
    pub fn read_ok(&self) -> bool {
        self.read_ok
    }

    pub fn load_from(path: &Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::parse(&text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(_) => Self { read_ok: false, ..Self::default() },
        }
    }

    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if !self.read_ok {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "cannot read the existing settings file, leaving it alone",
            ));
        }
        write_file(path, self.serialize().as_bytes())
    }

    pub fn load() -> Self {
        Self::load_from(&dir().join("ui.conf"))
    }

    pub fn save(&self) -> std::io::Result<()> {
        self.save_to(&dir().join("ui.conf"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ezsnes-config-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn the_directory_follows_the_system() {
        let env = |set: &'static [(&str, &str)]| {
            move |name: &str| set.iter().find(|(n, _)| *n == name).map(|(_, v)| OsString::from(v))
        };
        let all = env(&[
            ("HOME", "/h"),
            ("XDG_CONFIG_HOME", "/x"),
            ("LOCALAPPDATA", "/l"),
            ("USERPROFILE", "/u"),
        ]);
        assert_eq!(dir_from(true, all), Path::new("/l/ezsnes"));
        assert_eq!(dir_from(false, all), Path::new("/x/ezsnes"));
        let few = env(&[("HOME", "/h"), ("XDG_CONFIG_HOME", ""), ("USERPROFILE", "/u")]);
        assert_eq!(dir_from(true, few), Path::new("/u/AppData/Local/ezsnes"));
        assert_eq!(dir_from(false, few), Path::new("/h/.config/ezsnes"));
        assert_eq!(dir_from(true, env(&[])), Path::new("./ezsnes"));
        assert_eq!(dir_from(false, env(&[])), Path::new("./ezsnes"));
    }

    #[test]
    fn a_failed_write_keeps_the_old_file() {
        let root = temp("write");
        let file = root.join("deep/ui.conf");
        write_file(&file, b"old").unwrap();
        write_file(&file, b"new").unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"new");
        assert_eq!(std::fs::read_dir(root.join("deep")).unwrap().count(), 1, "no temp file left");
        // A folder in the way cannot be replaced by the rename; the old
        // bytes stay put and the temp file is cleaned up.
        let blocked = root.join("blocked");
        std::fs::create_dir_all(&blocked).unwrap();
        std::fs::write(blocked.join("keep"), b"x").unwrap();
        assert!(write_file(&blocked, b"lost").is_err());
        assert_eq!(std::fs::read(blocked.join("keep")).unwrap(), b"x");
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 2);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn round_trips_keeps_unknown_keys_and_ignores_junk() {
        let c = Config {
            last_dir: Some("/g/roms".into()),
            recent: vec!["/g/a.sfc".into(), "/g/b.sfc".into()],
            scale: 4,
            status: false,
            sound: false,
            fps_cap: 0,
            filter: Filter::Crt,
            ..Config::default()
        };
        assert_eq!(Config::parse(&c.serialize()), c);
        let d = Config::parse(
            "scale=3\nframe_cap=77\nfilter=hq9x\nnonsense\nlast_dir=\nrecent=/g/a.sfc\nrecent=/g/a.sfc\nrecent=\nfuture=1\n",
        );
        assert_eq!(d.last_dir, None, "an empty value is unset");
        assert_eq!((d.scale, d.fps_cap, d.filter), (1, 60, Filter::Nearest), "bad values are ignored");
        assert_eq!(d.recent, vec![PathBuf::from("/g/a.sfc")], "no duplicates");
        let text = d.serialize();
        assert!(text.contains("future=1\n"), "unknown keys kept");
        let again = Config::parse(&text);
        assert_eq!(again.serialize(), text, "a second save changes nothing");
    }

    #[test]
    fn recent_games_keep_order_and_limit() {
        let mut c = Config::default();
        for name in ["a", "b", "c", "a", "d", "e", "f"] {
            c.remember(Path::new(name));
        }
        let names: Vec<_> = c.recent.iter().map(|p| p.to_string_lossy().into_owned()).collect();
        assert_eq!(names, ["f", "e", "d", "a", "c"]);
        assert_eq!(Config::parse(&c.serialize()).recent, c.recent);
        // Past the limit on disk, only the first RECENT lines count.
        let many: String = (0..RECENT + 2).map(|i| format!("recent=/g/{i}.sfc\n")).collect();
        assert_eq!(Config::parse(&many).recent.len(), RECENT);
    }

    #[test]
    fn missing_file_gives_defaults_and_unreadable_one_is_left_alone() {
        let root = temp("load");
        let file = root.join("sub/ui.conf");
        let c = Config::load_from(&file);
        assert_eq!(c, Config::default());
        // Saving creates the folder and the file.
        let mut c = c;
        c.remember(Path::new("/g/a.sfc"));
        c.save_to(&file).unwrap();
        assert_eq!(Config::load_from(&file).recent, vec![PathBuf::from("/g/a.sfc")]);
        // A file that is not text is not ours to replace.
        let bad = root.join("bad.conf");
        std::fs::write(&bad, [0xff, 0xfe, 0x00, b'x']).unwrap();
        let mut c = Config::load_from(&bad);
        assert_eq!(c, Config { read_ok: false, ..Config::default() });
        c.remember(Path::new("/g/b.sfc"));
        assert!(c.save_to(&bad).is_err());
        assert_eq!(std::fs::read(&bad).unwrap(), [0xff, 0xfe, 0x00, b'x']);
        std::fs::remove_dir_all(&root).unwrap();
    }
}
