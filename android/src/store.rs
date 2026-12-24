//! What the app keeps in its private storage: the ROMs it was given, save
//! RAM, save states and a few settings.

use std::path::{Path, PathBuf};

use ezsnes::ui::config::write_file;
use ezsnes::video::Filter;

/// The app's files directory and the layout under it.
#[derive(Clone, Debug)]
pub struct Store {
    pub root: PathBuf,
}

impl Store {
    pub fn new(root: PathBuf) -> Self {
        Store { root }
    }

    /// ROMs copied in from the file picker.
    pub fn roms(&self) -> PathBuf {
        self.root.join("roms")
    }

    fn named(&self, dir: &str, rom: &Path, ext: &str) -> PathBuf {
        let stem = rom.file_stem().map_or_else(|| "game".into(), |s| s.to_string_lossy().into_owned());
        self.root.join(dir).join(format!("{stem}.{ext}"))
    }

    /// Battery-backed RAM.
    pub fn battery(&self, rom: &Path) -> PathBuf {
        self.named("saves", rom, "sav")
    }

    /// The cheat codes.
    pub fn cheats(&self, rom: &Path) -> PathBuf {
        self.named("cheats", rom, "txt")
    }

    /// The save-state slot.
    pub fn state(&self, rom: &Path) -> PathBuf {
        self.named("states", rom, "state")
    }

    /// Where play stopped when the app last went to the background.
    pub fn resume(&self, rom: &Path) -> PathBuf {
        self.named("states", rom, "resume")
    }

    fn settings_path(&self) -> PathBuf {
        self.root.join("ezsnes.conf")
    }

    /// The ROMs in the library, most recently played first.
    pub fn library(&self) -> Vec<PathBuf> {
        let Ok(dir) = std::fs::read_dir(self.roms()) else { return Vec::new() };
        let mut roms: Vec<(std::time::SystemTime, PathBuf)> = dir
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                let ext = p.extension().map(|e| e.to_string_lossy().to_ascii_lowercase());
                matches!(ext.as_deref(), Some("sfc" | "smc" | "zip"))
            })
            .map(|p| (std::fs::metadata(&p).and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH), p))
            .collect();
        roms.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        roms.into_iter().map(|(_, p)| p).collect()
    }

    /// Mark `rom` as just played (library order).
    pub fn touch(&self, rom: &Path) {
        if let Ok(f) = std::fs::File::options().append(true).open(rom) {
            let _ = f.set_modified(std::time::SystemTime::now());
        }
    }

    pub fn load_settings(&self) -> Settings {
        std::fs::read_to_string(self.settings_path()).map(|s| Settings::parse(&s)).unwrap_or_default()
    }

    pub fn save_settings(&self, s: &Settings) -> std::io::Result<()> {
        write_file(&self.settings_path(), s.to_text().as_bytes())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// The game last played, started again on launch.
    pub rom: Option<PathBuf>,
    pub filter: Filter,
    pub sound: bool,
    /// The "How to play" card has been shown once.
    pub tips_seen: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { rom: None, filter: Filter::Nearest, sound: true, tips_seen: false }
    }
}

impl Settings {
    fn parse(text: &str) -> Self {
        let mut s = Settings::default();
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            match k.trim() {
                "rom" if !v.trim().is_empty() => s.rom = Some(PathBuf::from(v.trim())),
                "filter" => s.filter = Filter::from_name(v.trim()).unwrap_or(s.filter),
                "sound" => s.sound = v.trim() != "0",
                "tips_seen" => s.tips_seen = v.trim() == "1",
                _ => {}
            }
        }
        s
    }

    fn to_text(&self) -> String {
        let rom = self.rom.as_ref().map(|p| p.display().to_string()).unwrap_or_default();
        format!(
            "rom={rom}\nfilter={}\nsound={}\ntips_seen={}\n",
            self.filter.name(),
            u8::from(self.sound),
            u8::from(self.tips_seen)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_and_ignore_junk() {
        let s = Settings { rom: Some("/data/roms/game.sfc".into()), filter: Filter::Crt, sound: false, tips_seen: true };
        assert_eq!(Settings::parse(&s.to_text()), s);
        assert_eq!(Settings::parse("filter=nonsense\nwhat\n"), Settings::default());
    }

    #[test]
    fn files_are_named_after_the_rom() {
        let store = Store::new("/data".into());
        let rom = Path::new("/data/roms/Super Game (USA).sfc");
        assert_eq!(store.battery(rom), Path::new("/data/saves/Super Game (USA).sav"));
        assert_eq!(store.resume(rom), Path::new("/data/states/Super Game (USA).resume"));
    }
}
