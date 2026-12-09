//! USB HID keyboard usages (page 0x07), the key codes [`crate::InputEvent::Key`]
//! carries. They name physical key positions, independent of layout and OS,
//! so each side only needs one table to and from its own codes.

pub const A: u16 = 0x04;
/// Letters run A..=Z contiguously.
pub const Z: u16 = 0x1D;
/// Digits run 1..=9 then 0.
pub const DIGIT_1: u16 = 0x1E;
pub const DIGIT_5: u16 = 0x22;
pub const DIGIT_0: u16 = 0x27;
pub const ENTER: u16 = 0x28;
pub const ESCAPE: u16 = 0x29;
pub const BACKSPACE: u16 = 0x2A;
pub const TAB: u16 = 0x2B;
pub const SPACE: u16 = 0x2C;
pub const MINUS: u16 = 0x2D;
pub const EQUAL: u16 = 0x2E;
pub const BRACKET_LEFT: u16 = 0x2F;
pub const BRACKET_RIGHT: u16 = 0x30;
pub const BACKSLASH: u16 = 0x31;
pub const SEMICOLON: u16 = 0x33;
pub const QUOTE: u16 = 0x34;
pub const GRAVE: u16 = 0x35;
pub const COMMA: u16 = 0x36;
pub const PERIOD: u16 = 0x37;
pub const SLASH: u16 = 0x38;
pub const CAPS_LOCK: u16 = 0x39;
/// F1..=F12 are contiguous.
pub const F1: u16 = 0x3A;
pub const F12: u16 = 0x45;
pub const PRINT_SCREEN: u16 = 0x46;
pub const SCROLL_LOCK: u16 = 0x47;
pub const PAUSE: u16 = 0x48;
pub const INSERT: u16 = 0x49;
pub const HOME: u16 = 0x4A;
pub const PAGE_UP: u16 = 0x4B;
pub const DELETE: u16 = 0x4C;
pub const END: u16 = 0x4D;
pub const PAGE_DOWN: u16 = 0x4E;
pub const ARROW_RIGHT: u16 = 0x4F;
pub const ARROW_LEFT: u16 = 0x50;
pub const ARROW_DOWN: u16 = 0x51;
pub const ARROW_UP: u16 = 0x52;
pub const NUM_LOCK: u16 = 0x53;
pub const KP_ENTER: u16 = 0x58;
pub const KP_PLUS: u16 = 0x57;
/// The extra key next to left Shift on ISO keyboards.
pub const INTL_BACKSLASH: u16 = 0x64;
/// The context-menu key.
pub const MENU: u16 = 0x65;
pub const POWER: u16 = 0x66;
/// F13..=F24 are contiguous.
pub const F13: u16 = 0x68;
pub const F24: u16 = 0x73;
pub const HELP: u16 = 0x75;
pub const CUT: u16 = 0x7B;
pub const COPY: u16 = 0x7C;
pub const PASTE: u16 = 0x7D;
pub const MUTE: u16 = 0x7F;
pub const VOLUME_UP: u16 = 0x80;
pub const VOLUME_DOWN: u16 = 0x81;

pub const LEFT_CTRL: u16 = 0xE0;
pub const LEFT_SHIFT: u16 = 0xE1;
pub const LEFT_ALT: u16 = 0xE2;
/// Windows key / Command.
pub const LEFT_GUI: u16 = 0xE3;
pub const RIGHT_CTRL: u16 = 0xE4;
pub const RIGHT_SHIFT: u16 = 0xE5;
pub const RIGHT_ALT: u16 = 0xE6;
pub const RIGHT_GUI: u16 = 0xE7;

/// Letter `c` (`'a'..='z'`, any case).
pub const fn letter(c: char) -> u16 {
    A + (c.to_ascii_lowercase() as u16 - 'a' as u16)
}

pub fn is_modifier(hid: u16) -> bool {
    (LEFT_CTRL..=RIGHT_GUI).contains(&hid)
}
