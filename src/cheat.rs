//! Cheat codes: Pro Action Replay (and GameShark) `7E0DBE63`, and Game Genie
//! `DD62-6D61`. [`Cheats`] is one game's list, kept as a text file;
//! [`crate::machine::Machine::set_cheats`] puts the codes to work.

/// One byte held at one address of the CPU's 24-bit bus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Code {
    pub addr: u32,
    pub value: u8,
}

/// The Game Genie's digits, in the order of their values.
const GENIE: &[u8; 16] = b"DF4709156BC8A23E";

/// Which bit of the address each of the 24 bits after a Game Genie code's
/// value is, from the first digit on.
const GENIE_BITS: [u8; 24] = [
    15, 14, 13, 12, 7, 6, 5, 4, 9, 8, 23, 22, 21, 20, 3, 2, 1, 0, 19, 18, 17, 16, 11, 10,
];

impl Code {
    /// `AAAAAAVV`, eight hex digits.
    fn replay(s: &str) -> Option<Code> {
        let n = u32::from_str_radix(s, 16).ok()?;
        Some(Code { addr: n >> 8, value: n as u8 })
    }

    /// `VVxx-xxxx`, the dash already taken out.
    fn genie(s: &str) -> Option<Code> {
        let mut n = 0u32;
        for b in s.bytes() {
            n = n << 4 | GENIE.iter().position(|&g| g == b)? as u32;
        }
        let bit = |(i, &to): (usize, &u8)| (n >> (23 - i) & 1) << to;
        Some(Code { addr: GENIE_BITS.iter().enumerate().map(bit).sum(), value: (n >> 24) as u8 })
    }
}

/// Read one or more codes, in either format, with or without spaces, `+` or
/// commas between them. Returns them as one word, and what they do.
fn read_codes(text: &str) -> Option<(String, Vec<Code>)> {
    let packed: String = text.chars().filter(|c| !c.is_whitespace() && !"+,:".contains(*c)).collect();
    let packed = packed.to_ascii_uppercase();
    let (mut words, mut codes, mut rest) = (Vec::new(), Vec::new(), packed.as_str());
    while !rest.is_empty() {
        let genie = rest.as_bytes().get(4) == Some(&b'-');
        let (word, after) = rest.split_at_checked(if genie { 9 } else { 8 })?;
        let digits = word.replacen('-', "", 1);
        if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        codes.push(if genie { Code::genie(&digits) } else { Code::replay(&digits) }?);
        words.push(word);
        rest = after;
    }
    (!codes.is_empty()).then(|| (words.join("+"), codes))
}

/// A line of the list. One that is not a cheat (a remark, a mistyped code)
/// has no codes, and stays in the file as it is.
#[derive(Clone, Debug, PartialEq)]
struct Cheat {
    on: bool,
    code: String,
    name: String,
    codes: Vec<Code>,
}

impl Cheat {
    fn read(line: &str) -> Cheat {
        let line = line.trim();
        let (on, text) = match line.strip_prefix("[ ]") {
            Some(text) => (false, text),
            None => (true, line.strip_prefix("[x]").unwrap_or(line)),
        };
        let (code, name) = text.trim().split_once(char::is_whitespace).unwrap_or((text.trim(), ""));
        match read_codes(code) {
            Some((code, codes)) => Cheat { on, code, name: name.trim().into(), codes },
            None => Cheat { on: false, code: String::new(), name: line.into(), codes: Vec::new() },
        }
    }

    fn line(&self) -> String {
        if self.codes.is_empty() {
            return self.name.clone();
        }
        format!("[{}] {} {}", if self.on { 'x' } else { ' ' }, self.code, self.name).trim_end().into()
    }

    fn label(&self) -> String {
        match (self.codes.is_empty(), self.name.is_empty()) {
            (false, true) => format!("[{}] {}", if self.on { 'x' } else { ' ' }, self.code),
            (false, false) => format!("[{}] {}", if self.on { 'x' } else { ' ' }, self.name),
            (true, _) => format!("    {}", self.name),
        }
    }
}

/// What a text that is no code gets told.
pub const NOT_A_CODE: &str = "Not a code: try 7E0DBE63 or DD62-6D61";

/// What choosing an item of the cheat menu did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    /// The list changed: write it, and give the machine its codes.
    Changed,
    /// Ask for a new code.
    Add,
    Nothing,
}

/// The cheats of one game, and the menu that shows them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cheats {
    list: Vec<Cheat>,
    /// The menu asks which one to remove.
    removing: bool,
}

impl Cheats {
    /// Read a cheat file: one per line, `[x] 7E0DBE63 Always 99 lives`, with
    /// `[ ]` for one that is off.
    pub fn from_text(text: &str) -> Cheats {
        let list = text.lines().filter(|l| !l.trim().is_empty()).map(Cheat::read).collect();
        Cheats { list, removing: false }
    }

    pub fn to_text(&self) -> String {
        self.list.iter().map(|c| c.line() + "\n").collect()
    }

    /// The codes that are on.
    pub fn codes(&self) -> Vec<Code> {
        self.list.iter().filter(|c| c.on).flat_map(|c| c.codes.iter().copied()).collect()
    }

    /// Add one, switched on.
    pub fn add(&mut self, code: &str, name: &str) -> Result<(), String> {
        let (code, codes) = read_codes(code).ok_or(NOT_A_CODE)?;
        let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
        self.list.push(Cheat { on: true, code, name, codes });
        Ok(())
    }

    /// Open the menu: its cheats, then what can be done.
    pub fn open(&mut self) {
        self.removing = false;
    }

    pub fn title(&self) -> &'static str {
        if self.removing { "Remove which?" } else { "Cheats" }
    }

    pub fn items(&self) -> Vec<String> {
        let mut items: Vec<String> = self.list.iter().map(Cheat::label).collect();
        if !self.removing {
            items.push("Add a code...".into());
            if !self.list.is_empty() {
                items.push("Remove a code...".into());
            }
        }
        items
    }

    /// Item `i` of [`Cheats::items`] was chosen.
    pub fn choose(&mut self, i: usize) -> Choice {
        let n = self.list.len();
        if self.removing {
            self.removing = false;
            if i < n {
                self.list.remove(i);
                return Choice::Changed;
            }
        } else if let Some(c) = self.list.get_mut(i) {
            if !c.codes.is_empty() {
                c.on = !c.on;
                return Choice::Changed;
            }
        } else if i == n {
            return Choice::Add;
        } else {
            self.removing = true;
        }
        Choice::Nothing
    }

    /// Back: true when it only left the question which one to remove.
    pub fn back(&mut self) -> bool {
        std::mem::take(&mut self.removing)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn codes(text: &str) -> Option<Vec<(u32, u8)>> {
        read_codes(text).map(|(_, c)| c.iter().map(|c| (c.addr, c.value)).collect())
    }

    #[test]
    fn both_formats_are_read() {
        assert_eq!(codes("7E0DBE63"), Some(vec![(0x7E0DBE, 0x63)]));
        assert_eq!(codes("7e0dbe:63"), Some(vec![(0x7E0DBE, 0x63)]));
        // The instruction that takes a life in Super Mario World.
        assert_eq!(codes("C222-D4DD"), Some(vec![(0x00D0D8, 0xAD)]));
        assert_eq!(codes("c222-d4dd 7E0DBE63+7E0DBF05"), Some(vec![(0x00D0D8, 0xAD), (0x7E0DBE, 0x63), (0x7E0DBF, 5)]));
        for bad in ["", "7E0DBE6", "7E0DBE633", "7E0DBEXX", "C222-D4D", "C222-D4-D", "+E0DBE63", "Ünïcödé"] {
            assert_eq!(codes(bad), None, "{bad}");
        }
    }

    /// Every address bit of a Game Genie code lands once: ijkl qrst opab
    /// cduv wxef ghmn, for the address abcd efgh ijkl mnop qrst uvwx.
    #[test]
    fn the_game_genie_scramble_is_the_published_one() {
        let plain = "abcdefghijklmnopqrstuvwx";
        for (i, letter) in "ijklqrstopabcduvwxefghmn".chars().enumerate() {
            assert_eq!(GENIE_BITS[i] as usize, 23 - plain.find(letter).unwrap(), "{letter}");
        }
    }

    #[test]
    fn a_file_keeps_every_line() {
        let text = "# from a magazine\n[x] 7E0DBE63 Always 99 lives\n[ ] C222-D4DD\n7E0D 12 typo\n";
        let list = Cheats::from_text(text);
        assert_eq!(list.to_text(), text);
        assert_eq!(list.codes(), [Code { addr: 0x7E0DBE, value: 0x63 }]);
        // Without a box it is on.
        assert_eq!(Cheats::from_text("\n7e0dbe63\tLives\r\n").to_text(), "[x] 7E0DBE63 Lives\n");
    }

    #[test]
    fn the_menu_switches_adds_and_removes() {
        let mut c = Cheats::default();
        assert_eq!(c.items(), ["Add a code..."]);
        assert_eq!(c.choose(0), Choice::Add);
        assert!(c.add("7E0DBE", "").is_err());
        c.add("7E0DBE63", " Always\n99 ").unwrap();
        c.add("C222-D4DD", "").unwrap();
        assert_eq!(c.items(), ["[x] Always 99", "[x] C222-D4DD", "Add a code...", "Remove a code..."]);
        assert_eq!(c.choose(0), Choice::Changed);
        assert_eq!(c.codes(), [Code { addr: 0x00D0D8, value: 0xAD }]);
        assert_eq!(c.choose(3), Choice::Nothing);
        assert_eq!((c.title(), c.items().len()), ("Remove which?", 2));
        assert!(c.back() && !c.back());
        c.choose(3);
        assert_eq!(c.choose(1), Choice::Changed);
        assert_eq!(c.to_text(), "[ ] 7E0DBE63 Always 99\n");
    }
}
