//! The SNES pad as the keyboard and gamepads see it.
//!
//! Gamepads are read as an Xbox-layout [`PadButtons`] and mapped by position:
//! the bottom face button is B, the right A, the left Y and the top X, as on
//! the console's own pad. Bits are [`crate::machine::Button`]'s.

use crate::machine::Button;
use crate::ui::widgets::UiKey;

/// A gamepad's state in the standard (Xbox) layout, whatever the backend.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PadButtons(pub u16);

impl PadButtons {
    pub const UP: u16 = 1 << 0;
    pub const DOWN: u16 = 1 << 1;
    pub const LEFT: u16 = 1 << 2;
    pub const RIGHT: u16 = 1 << 3;
    /// A on Xbox, cross on PlayStation.
    pub const SOUTH: u16 = 1 << 4;
    pub const EAST: u16 = 1 << 5;
    pub const WEST: u16 = 1 << 6;
    pub const NORTH: u16 = 1 << 7;
    pub const BACK: u16 = 1 << 8;
    pub const START: u16 = 1 << 9;
    /// Shoulder buttons: the console's L and R.
    pub const LB: u16 = 1 << 10;
    pub const RB: u16 = 1 << 11;
    /// Triggers: rewind (held) and fast-forward (held).
    pub const LT: u16 = 1 << 12;
    pub const RT: u16 = 1 << 13;

    pub fn has(self, bits: u16) -> bool {
        self.0 & bits != 0
    }

    /// The SNES controller bits.
    pub fn snes(self) -> u16 {
        let map = [
            (Self::UP, Button::UP),
            (Self::DOWN, Button::DOWN),
            (Self::LEFT, Button::LEFT),
            (Self::RIGHT, Button::RIGHT),
            (Self::SOUTH, Button::B),
            (Self::EAST, Button::A),
            (Self::WEST, Button::Y),
            (Self::NORTH, Button::X),
            (Self::LB, Button::L),
            (Self::RB, Button::R),
            (Self::BACK, Button::SELECT),
            (Self::START, Button::START),
        ];
        map.iter().filter(|(p, _)| self.has(*p)).fold(0, |b, (_, n)| b | n)
    }

    /// Buttons down now that were up in `before`.
    pub fn pressed_since(self, before: PadButtons) -> PadButtons {
        PadButtons(self.0 & !before.0)
    }

    /// Back + Start, the moment the pair is complete: the pause menu.
    pub fn menu_combo(self, before: PadButtons) -> bool {
        let both = Self::BACK | Self::START;
        self.0 & both == both && before.0 & both != both
    }

    /// Menu keys for newly pressed buttons: D-pad to move, A or Start to
    /// choose, B to go back.
    pub fn menu_keys(self, before: PadButtons) -> Vec<UiKey> {
        let new = self.pressed_since(before);
        let map = [
            (Self::UP, UiKey::Up),
            (Self::DOWN, UiKey::Down),
            (Self::LEFT, UiKey::PageUp),
            (Self::RIGHT, UiKey::PageDown),
            (Self::SOUTH | Self::START, UiKey::Enter),
            (Self::EAST, UiKey::Escape),
        ];
        map.iter().filter(|(p, _)| new.has(*p)).map(|&(_, k)| k).collect()
    }
}

/// Keyboard layout as (button bits, label) for the Controls screen.
pub const KEYS: &[(u16, &str)] = &[
    (Button::UP | Button::DOWN | Button::LEFT | Button::RIGHT, "Arrows    D-pad"),
    (Button::B | Button::A, "Z / A     B / A"),
    (Button::Y | Button::X, "X / S     Y / X"),
    (Button::L | Button::R, "Q / W     L / R"),
    (Button::START, "Enter     Start"),
    (Button::SELECT, "R Shift   Select (or Backspace)"),
];

/// Front-end hotkeys, for the Controls screen.
pub const HOTKEYS: &[&str] = &[
    "F         Speed: normal, x2, x4, x8",
    "Tab       Fast-forward (hold)",
    "R         Rewind (hold)",
    "F5 / F9   Quick save / load",
    "F2        Next filter",
    "F12       Screenshot",
    "Esc / P   Pause menu",
    "Pad: Back+Start menu, LT/RT rewind/fast",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gamepad_maps_by_position() {
        let p = PadButtons(PadButtons::SOUTH | PadButtons::EAST | PadButtons::UP);
        assert_eq!(p.snes(), Button::B | Button::A | Button::UP);
        assert_eq!(PadButtons(PadButtons::WEST | PadButtons::LB).snes(), Button::Y | Button::L);
        assert_eq!(PadButtons(PadButtons::LT | PadButtons::RT).snes(), 0, "not game buttons");
        assert_eq!(PadButtons(0x0fff).snes(), 0x0fff, "every button is reachable");
    }

    #[test]
    fn gamepad_menu_combo_and_keys_fire_once() {
        let none = PadButtons(0);
        let back = PadButtons(PadButtons::BACK);
        let both = PadButtons(PadButtons::BACK | PadButtons::START);
        assert!(both.menu_combo(back));
        assert!(!both.menu_combo(both), "held, not pressed again");
        let down = PadButtons(PadButtons::DOWN | PadButtons::SOUTH);
        assert_eq!(down.menu_keys(none), vec![UiKey::Down, UiKey::Enter]);
        assert!(down.menu_keys(down).is_empty());
    }

    #[test]
    fn every_button_is_on_the_controls_screen_once() {
        let mut seen = 0;
        for &(bits, _) in KEYS {
            assert_eq!(seen & bits, 0, "duplicate {bits:#x}");
            seen |= bits;
        }
        assert_eq!(seen, 0x0fff);
    }
}
