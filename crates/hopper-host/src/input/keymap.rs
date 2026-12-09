//! USB HID usages to each OS's key codes. Pure tables, so they are tested
//! on every OS even though each host only uses its own.

use hopper_proto::hid;

/// A Windows key: a set-1 scan code (layout independent, so the host's own
/// keyboard layout applies, like a real keyboard), or a virtual key for the
/// few keys whose scan codes `SendInput` can't express.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WinKey {
    Scan { code: u16, extended: bool },
    Virtual(u16),
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn hid_to_windows(usage: u16) -> Option<WinKey> {
    const LETTERS: [u16; 26] = [
        0x1E, 0x30, 0x2E, 0x20, 0x12, 0x21, 0x22, 0x23, 0x17, 0x24, 0x25, 0x26, 0x32, 0x31, 0x18,
        0x19, 0x10, 0x13, 0x1F, 0x14, 0x16, 0x2F, 0x11, 0x2D, 0x15, 0x2C,
    ];
    let s = |code| {
        Some(WinKey::Scan {
            code,
            extended: false,
        })
    };
    let e = |code| {
        Some(WinKey::Scan {
            code,
            extended: true,
        })
    };
    match usage {
        hid::A..=hid::Z => s(LETTERS[(usage - hid::A) as usize]),
        // 1..9 then 0 are scan codes 0x02..=0x0B in the same order.
        hid::DIGIT_1..=hid::DIGIT_0 => s(0x02 + (usage - hid::DIGIT_1)),
        hid::ENTER => s(0x1C),
        hid::ESCAPE => s(0x01),
        hid::BACKSPACE => s(0x0E),
        hid::TAB => s(0x0F),
        hid::SPACE => s(0x39),
        hid::MINUS => s(0x0C),
        hid::EQUAL => s(0x0D),
        hid::BRACKET_LEFT => s(0x1A),
        hid::BRACKET_RIGHT => s(0x1B),
        hid::BACKSLASH | 0x32 => s(0x2B),
        hid::SEMICOLON => s(0x27),
        hid::QUOTE => s(0x28),
        hid::GRAVE => s(0x29),
        hid::COMMA => s(0x33),
        hid::PERIOD => s(0x34),
        hid::SLASH => s(0x35),
        hid::CAPS_LOCK => s(0x3A),
        // F1..F10 are 0x3B..=0x44.
        0x3A..=0x43 => s(0x3B + (usage - 0x3A)),
        0x44 => s(0x57),
        0x45 => s(0x58),
        hid::PRINT_SCREEN => e(0x37),
        hid::SCROLL_LOCK => s(0x46),
        // Pause is E1 1D 45 and NumLock collides with it; use VK_PAUSE/VK_NUMLOCK.
        hid::PAUSE => Some(WinKey::Virtual(0x13)),
        hid::INSERT => e(0x52),
        hid::HOME => e(0x47),
        hid::PAGE_UP => e(0x49),
        hid::DELETE => e(0x53),
        hid::END => e(0x4F),
        hid::PAGE_DOWN => e(0x51),
        hid::ARROW_RIGHT => e(0x4D),
        hid::ARROW_LEFT => e(0x4B),
        hid::ARROW_DOWN => e(0x50),
        hid::ARROW_UP => e(0x48),
        hid::NUM_LOCK => Some(WinKey::Virtual(0x90)),
        0x54 => e(0x35), // keypad /
        0x55 => s(0x37), // keypad *
        0x56 => s(0x4A), // keypad -
        0x57 => s(0x4E), // keypad +
        hid::KP_ENTER => e(0x1C),
        0x59 => s(0x4F), // keypad 1
        0x5A => s(0x50),
        0x5B => s(0x51),
        0x5C => s(0x4B),
        0x5D => s(0x4C),
        0x5E => s(0x4D),
        0x5F => s(0x47),
        0x60 => s(0x48),
        0x61 => s(0x49), // keypad 9
        0x62 => s(0x52), // keypad 0
        0x63 => s(0x53), // keypad .
        hid::INTL_BACKSLASH => s(0x56),
        hid::MENU => e(0x5D),
        0x67 => s(0x59), // keypad =
        // F13..F23 are 0x64..=0x6E, F24 is 0x76.
        0x68..=0x72 => s(0x64 + (usage - 0x68)),
        hid::F24 => s(0x76),
        hid::MUTE => e(0x20),
        hid::VOLUME_UP => e(0x30),
        hid::VOLUME_DOWN => e(0x2E),
        hid::LEFT_CTRL => s(0x1D),
        hid::LEFT_SHIFT => s(0x2A),
        hid::LEFT_ALT => s(0x38),
        hid::LEFT_GUI => e(0x5B),
        hid::RIGHT_CTRL => e(0x1D),
        hid::RIGHT_SHIFT => s(0x36),
        hid::RIGHT_ALT => e(0x38),
        hid::RIGHT_GUI => e(0x5C),
        _ => None,
    }
}

/// macOS virtual key codes (`kVK_*` from Carbon's Events.h). These are
/// positions on an ANSI keyboard; the Mac's own layout gives the character.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn hid_to_mac(usage: u16) -> Option<u16> {
    const LETTERS: [u16; 26] = [
        0x00, 0x0B, 0x08, 0x02, 0x0E, 0x03, 0x05, 0x04, 0x22, 0x26, 0x28, 0x25, 0x2E, 0x2D, 0x1F,
        0x23, 0x0C, 0x0F, 0x01, 0x11, 0x20, 0x09, 0x0D, 0x07, 0x10, 0x06,
    ];
    // 1..9, 0.
    const DIGITS: [u16; 10] = [0x12, 0x13, 0x14, 0x15, 0x17, 0x16, 0x1A, 0x1C, 0x19, 0x1D];
    // F1..F20.
    const FKEYS: [u16; 20] = [
        0x7A, 0x78, 0x63, 0x76, 0x60, 0x61, 0x62, 0x64, 0x65, 0x6D, 0x67, 0x6F, 0x69, 0x6B, 0x71,
        0x6A, 0x40, 0x4F, 0x50, 0x5A,
    ];
    // Keypad 1..9, 0.
    const KEYPAD: [u16; 10] = [0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5B, 0x5C, 0x52];
    Some(match usage {
        hid::A..=hid::Z => LETTERS[(usage - hid::A) as usize],
        hid::DIGIT_1..=hid::DIGIT_0 => DIGITS[(usage - hid::DIGIT_1) as usize],
        hid::ENTER => 0x24,
        hid::ESCAPE => 0x35,
        hid::BACKSPACE => 0x33,
        hid::TAB => 0x30,
        hid::SPACE => 0x31,
        hid::MINUS => 0x1B,
        hid::EQUAL => 0x18,
        hid::BRACKET_LEFT => 0x21,
        hid::BRACKET_RIGHT => 0x1E,
        hid::BACKSLASH | 0x32 => 0x2A,
        hid::SEMICOLON => 0x29,
        hid::QUOTE => 0x27,
        hid::GRAVE => 0x32,
        hid::COMMA => 0x2B,
        hid::PERIOD => 0x2F,
        hid::SLASH => 0x2C,
        hid::CAPS_LOCK => 0x39,
        hid::F1..=hid::F12 => FKEYS[(usage - hid::F1) as usize],
        hid::F13..=0x6F => FKEYS[(12 + usage - hid::F13) as usize],
        // Insert is Help on Mac keyboards.
        hid::INSERT | hid::HELP => 0x72,
        hid::HOME => 0x73,
        hid::PAGE_UP => 0x74,
        hid::DELETE => 0x75,
        hid::END => 0x77,
        hid::PAGE_DOWN => 0x79,
        hid::ARROW_RIGHT => 0x7C,
        hid::ARROW_LEFT => 0x7B,
        hid::ARROW_DOWN => 0x7D,
        hid::ARROW_UP => 0x7E,
        // Num Lock sits where Clear does.
        hid::NUM_LOCK => 0x47,
        0x54 => 0x4B, // keypad /
        0x55 => 0x43, // keypad *
        0x56 => 0x4E, // keypad -
        0x57 => 0x45, // keypad +
        hid::KP_ENTER => 0x4C,
        0x59..=0x62 => KEYPAD[(usage - 0x59) as usize],
        0x63 => 0x41, // keypad .
        0x67 => 0x51, // keypad =
        hid::INTL_BACKSLASH => 0x0A,
        hid::MENU => 0x6E,
        hid::MUTE => 0x4A,
        hid::VOLUME_UP => 0x48,
        hid::VOLUME_DOWN => 0x49,
        hid::LEFT_CTRL => 0x3B,
        hid::LEFT_SHIFT => 0x38,
        hid::LEFT_ALT => 0x3A,
        hid::LEFT_GUI => 0x37,
        hid::RIGHT_CTRL => 0x3E,
        hid::RIGHT_SHIFT => 0x3C,
        hid::RIGHT_ALT => 0x3D,
        hid::RIGHT_GUI => 0x36,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_spot_checks() {
        let scan = |c| {
            Some(WinKey::Scan {
                code: c,
                extended: false,
            })
        };
        let ext = |c| {
            Some(WinKey::Scan {
                code: c,
                extended: true,
            })
        };
        assert_eq!(hid_to_windows(hid::letter('q')), scan(0x10));
        assert_eq!(hid_to_windows(hid::letter('z')), scan(0x2C));
        assert_eq!(hid_to_windows(hid::DIGIT_1), scan(0x02));
        assert_eq!(hid_to_windows(hid::DIGIT_0), scan(0x0B));
        assert_eq!(hid_to_windows(hid::F1), scan(0x3B));
        assert_eq!(hid_to_windows(hid::F12), scan(0x58));
        assert_eq!(hid_to_windows(hid::F13), scan(0x64));
        assert_eq!(hid_to_windows(hid::ARROW_UP), ext(0x48));
        assert_eq!(hid_to_windows(hid::LEFT_GUI), ext(0x5B));
        assert_eq!(hid_to_windows(hid::RIGHT_ALT), ext(0x38));
    }

    #[test]
    fn mac_spot_checks() {
        assert_eq!(hid_to_mac(hid::letter('a')), Some(0x00));
        assert_eq!(hid_to_mac(hid::letter('q')), Some(0x0C));
        assert_eq!(hid_to_mac(hid::DIGIT_5), Some(0x17));
        assert_eq!(hid_to_mac(hid::DIGIT_0), Some(0x1D));
        assert_eq!(hid_to_mac(hid::F1), Some(0x7A));
        assert_eq!(hid_to_mac(hid::F12), Some(0x6F));
        assert_eq!(hid_to_mac(hid::F13), Some(0x69));
        assert_eq!(hid_to_mac(hid::LEFT_GUI), Some(0x37));
        assert_eq!(hid_to_mac(hid::ARROW_LEFT), Some(0x7B));
    }

    /// Every key the client can send has a code on both hosts, and no two
    /// keys land on the same code.
    #[test]
    fn tables_cover_the_keyboard_without_collisions() {
        let keyboard: Vec<u16> = (hid::A..=hid::F12)
            .chain(hid::PRINT_SCREEN..=0x63)
            .chain([hid::INTL_BACKSLASH, hid::MENU])
            .chain(hid::LEFT_CTRL..=hid::RIGHT_GUI)
            .filter(|u| *u != 0x32) // non-US #, shares a position with backslash
            .collect();
        let mut win = std::collections::HashSet::new();
        let mut mac = std::collections::HashSet::new();
        for u in &keyboard {
            let w = hid_to_windows(*u).unwrap_or_else(|| panic!("no Windows key for {u:#x}"));
            assert!(win.insert(w), "Windows collision at {u:#x}");
            // Macs have no Print Screen, Scroll Lock or Pause.
            if (hid::PRINT_SCREEN..=hid::PAUSE).contains(u) {
                assert_eq!(hid_to_mac(*u), None);
                continue;
            }
            let m = hid_to_mac(*u).unwrap_or_else(|| panic!("no Mac key for {u:#x}"));
            assert!(mac.insert(m), "Mac collision at {u:#x}");
        }
    }
}
