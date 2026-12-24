//! UI widgets as plain state machines (testable without a window): a menu
//! list and a file browser built on it.

use std::path::{Path, PathBuf};

use super::draw::{self, color};
use super::fb::Framebuffer;

/// Keys the widgets understand (the window maps host keys onto these).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiKey {
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
    Enter,
    Back,
    Escape,
}

/// What a widget did with a key or click.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    None,
    Activate(usize),
    Cancel,
}

/// A vertical list with a selection, a scroll window and a title.
pub struct Menu {
    pub title: String,
    pub items: Vec<String>,
    pub selected: usize,
    /// Draw the selection bar (off for read-only panels).
    pub highlight: bool,
    scroll: usize,
    /// Visible rows; set by the layout when drawn.
    rows: usize,
    /// The panel is at least this wide (pixels), so it does not change size
    /// as item labels do.
    pub min_width: usize,
    /// Last drawn geometry, for mouse hit tests: (x, y, w, row height).
    geom: (i32, i32, usize, usize),
}

impl Menu {
    pub fn new(title: &str, items: Vec<String>) -> Self {
        Self {
            title: title.to_string(),
            items,
            selected: 0,
            highlight: true,
            scroll: 0,
            rows: 10,
            min_width: 0,
            geom: (0, 0, 0, 1),
        }
    }

    pub fn set_items(&mut self, items: Vec<String>) {
        self.items = items;
        self.selected = self.selected.min(self.items.len().saturating_sub(1));
        self.clamp_scroll();
    }

    fn clamp_scroll(&mut self) {
        if self.selected < self.scroll {
            self.scroll = self.selected;
        }
        if self.selected >= self.scroll + self.rows {
            self.scroll = self.selected + 1 - self.rows;
        }
    }

    pub fn key(&mut self, k: UiKey) -> Event {
        let n = self.items.len();
        if n == 0 {
            return if k == UiKey::Escape || k == UiKey::Back {
                Event::Cancel
            } else {
                Event::None
            };
        }
        let page = self.rows.max(1);
        match k {
            UiKey::Up => self.selected = (self.selected + n - 1) % n,
            UiKey::Down => self.selected = (self.selected + 1) % n,
            UiKey::PageUp => self.selected = self.selected.saturating_sub(page),
            UiKey::PageDown => self.selected = (self.selected + page).min(n - 1),
            UiKey::Home => self.selected = 0,
            UiKey::End => self.selected = n - 1,
            UiKey::Enter => return Event::Activate(self.selected),
            UiKey::Back | UiKey::Escape => return Event::Cancel,
        }
        self.clamp_scroll();
        Event::None
    }

    /// The item under (x, y) in the last drawn layout.
    pub fn item_at(&self, x: i32, y: i32) -> Option<usize> {
        let (gx, gy, gw, rh) = self.geom;
        if x < gx || x >= gx + gw as i32 || y < gy {
            return None;
        }
        let row = ((y - gy) as usize) / rh.max(1);
        let i = self.scroll + row;
        (row < self.rows && i < self.items.len()).then_some(i)
    }

    /// Mouse: hovering selects, a click activates.
    pub fn mouse(&mut self, x: i32, y: i32, clicked: bool) -> Event {
        match self.item_at(x, y) {
            Some(i) => {
                self.selected = i;
                if clicked {
                    Event::Activate(i)
                } else {
                    Event::None
                }
            }
            None => Event::None,
        }
    }

    /// Draw as a centred panel occupying at most `max_rows` rows.
    pub fn draw(&mut self, fb: &mut Framebuffer, max_rows: usize, scale: usize, translucent: bool) {
        let lh = draw::line_height(scale);
        let widest = self
            .items
            .iter()
            .map(|s| draw::text_width(s, scale))
            .chain([draw::text_width(&self.title, scale)])
            .max()
            .unwrap_or(0)
            .max(self.min_width);
        let w = (widest + 8 * scale * 4).min(fb.width() - 16);
        self.rows = max_rows.min(self.items.len()).max(1);
        let h = lh * (self.rows + 2) + 4 * scale;
        let x = ((fb.width() - w) / 2) as i32;
        let y = ((fb.height().saturating_sub(h)) / 2) as i32;
        draw::panel(fb, x, y, w, h, translucent);
        let pad = 6 * scale as i32;
        draw::text(fb, x + pad, y + pad / 2, &self.title, color::ACCENT, scale);
        draw::fill(fb, x + 1, y + lh as i32 + pad / 2, w - 2, 1, color::BORDER);
        let top = y + lh as i32 + pad;
        self.geom = (x + 2, top, w - 4, lh);
        self.clamp_scroll();
        for (row, i) in (self.scroll..self.items.len()).take(self.rows).enumerate() {
            let iy = top + (row * lh) as i32;
            let lit = self.highlight && i == self.selected;
            if lit {
                draw::fill(fb, x + 2, iy - scale as i32, w - 4, lh, color::SELECT);
            }
            let label = draw::ellipsize(&self.items[i], w - 2 * pad as usize, scale);
            let c = if lit || !self.highlight {
                color::TEXT
            } else {
                color::DIM
            };
            draw::text(fb, x + pad, iy, &label, c, scale);
        }
        if self.items.len() > self.rows {
            let more = format!("{}/{}", self.selected + 1, self.items.len());
            let tw = draw::text_width(&more, scale) as i32;
            draw::text(
                fb,
                x + w as i32 - pad - tw,
                y + pad / 2,
                &more,
                color::DIM,
                scale,
            );
        }
    }
}

/// A directory browser: directories first, then files; `..` goes up.
pub struct Browser {
    pub dir: PathBuf,
    entries: Vec<(String, bool)>,
    pub menu: Menu,
    /// File extensions shown (lower case); empty shows every file.
    extensions: Vec<&'static str>,
}

/// What the browser did.
#[derive(Debug, PartialEq, Eq)]
pub enum Pick {
    None,
    File(PathBuf),
    Cancel,
}

impl Browser {
    pub fn new(title: &str, dir: &Path) -> Self {
        let mut b = Self {
            dir: dir.to_path_buf(),
            entries: Vec::new(),
            menu: Menu::new(title, Vec::new()),
            extensions: Vec::new(),
        };
        b.refresh();
        b
    }

    /// Show only files with these extensions (and folders).
    pub fn only(mut self, extensions: &[&'static str]) -> Self {
        self.extensions = extensions.to_vec();
        self.refresh();
        self
    }

    fn shows(&self, name: &str) -> bool {
        self.extensions.is_empty()
            || Path::new(name)
                .extension()
                .is_some_and(|e| self.extensions.iter().any(|x| e.eq_ignore_ascii_case(x)))
    }

    fn refresh(&mut self) {
        let mut dirs = Vec::new();
        let mut files = Vec::new();
        if let Ok(rd) = std::fs::read_dir(&self.dir) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') {
                    continue;
                }
                match e.file_type() {
                    Ok(t) if t.is_dir() => dirs.push(name),
                    Ok(_) if self.shows(&name) => files.push(name),
                    Ok(_) => {}
                    Err(_) => {}
                }
            }
        }
        dirs.sort_by_key(|s| s.to_lowercase());
        files.sort_by_key(|s| s.to_lowercase());
        self.entries = Vec::new();
        if self.dir.parent().is_some() {
            self.entries.push(("..".into(), true));
        } else if cfg!(windows) {
            // At the top of a drive: the way to the others.
            let drives = ('A'..='Z').map(|c| format!("{c}:\\"));
            let others = drives.filter(|d| Path::new(d) != self.dir && Path::new(d).is_dir());
            self.entries.extend(others.map(|d| (d, true)));
        }
        self.entries.extend(dirs.into_iter().map(|d| (d, true)));
        self.entries.extend(files.into_iter().map(|f| (f, false)));
        let labels = self
            .entries
            .iter()
            .map(|(n, d)| match d {
                true if !n.ends_with('\\') => format!("{n}/"),
                _ => n.clone(),
            })
            .collect();
        self.menu.selected = 0;
        self.menu.set_items(labels);
    }

    fn open(&mut self, i: usize) -> Pick {
        let Some((name, is_dir)) = self.entries.get(i).cloned() else {
            return Pick::None;
        };
        if name == ".." {
            self.up();
            return Pick::None;
        }
        let path = self.dir.join(&name);
        if is_dir {
            self.dir = path;
            self.refresh();
            Pick::None
        } else {
            Pick::File(path)
        }
    }

    fn up(&mut self) {
        if let Some(p) = self.dir.parent() {
            let from = self
                .dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned());
            self.dir = p.to_path_buf();
            self.refresh();
            // Land on the directory we came from.
            if let Some(from) = from
                && let Some(i) = self.entries.iter().position(|(n, _)| *n == from)
            {
                self.menu.selected = i;
            }
        }
    }

    pub fn key(&mut self, k: UiKey) -> Pick {
        match (k, self.menu.key(k)) {
            (UiKey::Back, _) => {
                self.up();
                Pick::None
            }
            (_, Event::Activate(i)) => self.open(i),
            (_, Event::Cancel) => Pick::Cancel,
            _ => Pick::None,
        }
    }

    pub fn mouse(&mut self, x: i32, y: i32, clicked: bool) -> Pick {
        match self.menu.mouse(x, y, clicked) {
            Event::Activate(i) => self.open(i),
            _ => Pick::None,
        }
    }

    /// A full-width panel of the folder, with a key hint underneath.
    pub fn draw(&mut self, fb: &mut Framebuffer, scale: usize) {
        self.menu.title = draw::ellipsize(
            &self.dir.display().to_string(),
            fb.width() - 64 * scale,
            scale,
        );
        // As wide as the window allows: file names are long.
        self.menu.min_width = fb.width();
        let rows = (fb.height() / draw::line_height(scale)).saturating_sub(6);
        self.menu.draw(fb, rows, scale, false);
        let hint = "Enter open   Backspace up a folder   Esc back";
        let hw = draw::text_width(hint, 1) as i32;
        draw::text(fb, (fb.width() as i32 - hw) / 2, fb.height() as i32 - 20, hint, color::DIM, 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_wraps_pages_and_activates() {
        let mut m = Menu::new("t", (0..30).map(|i| i.to_string()).collect());
        assert_eq!(m.key(UiKey::Up), Event::None);
        assert_eq!(m.selected, 29, "Up from the top wraps");
        m.key(UiKey::Home);
        m.key(UiKey::PageDown);
        assert_eq!(m.selected, 10);
        assert_eq!(m.key(UiKey::Enter), Event::Activate(10));
        assert_eq!(m.key(UiKey::Escape), Event::Cancel);
    }

    #[test]
    fn menu_mouse_hit_test_follows_the_drawn_layout() {
        let mut fb = Framebuffer::new(320, 240);
        let mut m = Menu::new("Menu", vec!["One".into(), "Two".into(), "Three".into()]);
        m.draw(&mut fb, 10, 1, false);
        let (x, y, _, rh) = m.geom;
        assert_eq!(m.mouse(x + 3, y + rh as i32 + 1, false), Event::None);
        assert_eq!(m.selected, 1, "hover selects");
        assert_eq!(m.mouse(x + 3, y + 1, true), Event::Activate(0));
        assert_eq!(m.item_at(-5, -5), None);
    }

    #[test]
    fn browser_lists_dirs_first_and_picks_files() {
        let root = std::env::temp_dir().join(format!("ezsnes-ui-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("b.iso"), b"x").unwrap();
        std::fs::write(root.join("a.bin"), b"x").unwrap();
        let mut b = Browser::new("pick", &root);
        assert_eq!(b.menu.items, vec!["../", "sub/", "a.bin", "b.iso"]);
        b.menu.selected = 1;
        assert_eq!(b.key(UiKey::Enter), Pick::None);
        assert_eq!(b.dir, root.join("sub"));
        assert_eq!(b.key(UiKey::Back), Pick::None);
        assert_eq!(b.dir, root);
        assert_eq!(
            b.menu.items[b.menu.selected], "sub/",
            "lands on where it came from"
        );
        b.menu.selected = 3;
        assert_eq!(b.key(UiKey::Enter), Pick::File(root.join("b.iso")));
        let b = Browser::new("pick", &root).only(&["iso"]);
        assert_eq!(b.menu.items, vec!["../", "sub/", "b.iso"]);
        std::fs::remove_dir_all(&root).unwrap();
    }
}
