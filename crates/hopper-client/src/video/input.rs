//! Turning this window's keyboard and mouse into [`InputEvent`]s for the
//! host.
//!
//! Keys are sent by physical position (USB HID usages), so the host's own
//! keyboard layout decides the character, as if the keyboard were plugged
//! into it. Between a Mac and a PC, Command and Control swap places by
//! default, so copy/paste and friends stay under the same fingers.

use eframe::egui::{self, Event, Key, PointerButton, Pos2, Rect};
use hopper_proto::{InputEvent, MouseButton, hid};
use hopper_tailscale::OsKind;

/// Wheel points that make one "line" (about one notch on a PC mouse).
const POINTS_PER_LINE: f32 = 50.0;

/// What the person pressed that the client handles itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Local {
    ToggleStats,
    ToggleFullscreen,
}

pub struct InputCapture {
    /// Swap Command and Control (Mac client and PC host or the reverse).
    swap: bool,
    /// The client is a Mac (affects how a stuck Command key is handled).
    mac_client: bool,
    keys: Vec<u16>,
    buttons: Vec<MouseButton>,
    /// Last position sent, normalised.
    sent_pos: Option<(f32, f32)>,
}

impl InputCapture {
    pub fn new(host_os: Option<OsKind>, swap_cmd_ctrl: bool) -> Self {
        let mac_client = cfg!(target_os = "macos");
        let mac_host = match host_os {
            Some(OsKind::MacOs) => Some(true),
            Some(OsKind::Windows | OsKind::Linux) => Some(false),
            _ => None,
        };
        Self {
            swap: swap_cmd_ctrl && mac_host.is_some_and(|m| m != mac_client),
            mac_client,
            keys: Vec::new(),
            buttons: Vec::new(),
            sent_pos: None,
        }
    }

    /// Whether Command and Control are swapped for this host.
    pub fn swapped(&self) -> bool {
        self.swap
    }

    /// Handles this frame's events. `video` is where the stream is drawn;
    /// clicks elsewhere, or on the client's own toolbar, stay local.
    pub fn process(
        &mut self,
        ctx: &egui::Context,
        video: Rect,
        send: &mut dyn FnMut(InputEvent),
    ) -> Vec<Local> {
        let mut local = Vec::new();
        let (events, modifiers) = ctx.input(|i| (i.events.clone(), i.modifiers));
        let over_ui = |pos: Pos2| {
            ctx.layer_id_at(pos)
                .is_some_and(|l| l.order != egui::Order::Background)
        };
        let normalise = |pos: Pos2| {
            (
                ((pos.x - video.min.x) / video.width()).clamp(0.0, 1.0),
                ((pos.y - video.min.y) / video.height()).clamp(0.0, 1.0),
            )
        };
        let mut moved_to = None;
        for ev in events {
            match ev {
                Event::Key {
                    key,
                    physical_key,
                    pressed,
                    ..
                } => {
                    let key = physical_key.unwrap_or(key);
                    // Ctrl+Alt+Shift (Ctrl+Option+Shift on a Mac) + S / F.
                    if pressed && modifiers.ctrl && modifiers.alt && modifiers.shift {
                        let l = match key {
                            Key::S => Some(Local::ToggleStats),
                            Key::F => Some(Local::ToggleFullscreen),
                            _ => None,
                        };
                        if let Some(l) = l {
                            local.push(l);
                            continue;
                        }
                    }
                    let Some(usage) = key_to_hid(key) else {
                        continue;
                    };
                    let usage = self.map_modifier(usage);
                    self.key(usage, pressed, send);
                }
                // The clipboard shortcuts (Cmd/Ctrl+C, X, V) arrive as these
                // instead of a key press; the release still comes as a key.
                Event::Copy => self.tap(hid::letter('c'), send),
                Event::Cut => self.tap(hid::letter('x'), send),
                Event::Paste(_) => self.tap(hid::letter('v'), send),
                Event::PointerMoved(pos) => {
                    if self.buttons.is_empty() && (!video.contains(pos) || over_ui(pos)) {
                        continue;
                    }
                    moved_to = Some(normalise(pos));
                }
                Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    ..
                } => {
                    let Some(button) = mouse_button(button) else {
                        continue;
                    };
                    if pressed {
                        if !video.contains(pos) || over_ui(pos) || self.buttons.contains(&button) {
                            continue;
                        }
                        // Make sure the press lands where the pointer is.
                        self.move_to(normalise(pos), send);
                        moved_to = None;
                        self.buttons.push(button);
                    } else if self.buttons.contains(&button) {
                        if let Some(p) = moved_to.take() {
                            self.move_to(p, send);
                        }
                        self.buttons.retain(|b| *b != button);
                    } else {
                        continue;
                    }
                    send(InputEvent::MouseButton {
                        button,
                        down: pressed,
                    });
                }
                Event::MouseWheel { unit, delta, .. } => {
                    let pos = ctx.input(|i| i.pointer.latest_pos());
                    if !pos.is_some_and(|p| video.contains(p) && !over_ui(p)) {
                        continue;
                    }
                    let lines = match unit {
                        egui::MouseWheelUnit::Line => delta,
                        egui::MouseWheelUnit::Point => delta / POINTS_PER_LINE,
                        egui::MouseWheelUnit::Page => delta * 10.0,
                    };
                    // egui's delta says which way the content moves (+x =
                    // right, revealing the left); the protocol says which
                    // way to scroll.
                    send(InputEvent::Scroll {
                        dx: -lines.x,
                        dy: lines.y,
                    });
                }
                Event::WindowFocused(false) => self.release_all(send),
                _ => {}
            }
        }
        if let Some(p) = moved_to {
            self.move_to(p, send);
        }
        local
    }

    fn move_to(&mut self, p: (f32, f32), send: &mut dyn FnMut(InputEvent)) {
        if self.sent_pos != Some(p) {
            self.sent_pos = Some(p);
            send(InputEvent::MouseMove { x: p.0, y: p.1 });
        }
    }

    fn key(&mut self, usage: u16, down: bool, send: &mut dyn FnMut(InputEvent)) {
        if down {
            if !self.keys.contains(&usage) {
                self.keys.push(usage);
            }
            // Repeats go through too; the host sees a key that is already
            // down and repeats it.
            send(InputEvent::Key {
                hid_usage: usage,
                down: true,
            });
            return;
        }
        if !self.keys.contains(&usage) {
            return;
        }
        self.keys.retain(|k| *k != usage);
        send(InputEvent::Key {
            hid_usage: usage,
            down: false,
        });
        // macOS doesn't report a key's release while Command is held, so
        // letting go of Command also lets go of the keys pressed with it.
        if self.mac_client && self.is_mac_command(usage) {
            for k in self.keys.clone() {
                if !hid::is_modifier(k) {
                    self.key(k, false, send);
                }
            }
        }
    }

    fn is_mac_command(&self, sent: u16) -> bool {
        let gui = matches!(sent, hid::LEFT_GUI | hid::RIGHT_GUI);
        let ctrl = matches!(sent, hid::LEFT_CTRL | hid::RIGHT_CTRL);
        if self.swap { ctrl } else { gui }
    }

    /// Press and release, for keys whose press egui reported as something
    /// else.
    fn tap(&mut self, usage: u16, send: &mut dyn FnMut(InputEvent)) {
        send(InputEvent::Key {
            hid_usage: usage,
            down: true,
        });
        send(InputEvent::Key {
            hid_usage: usage,
            down: false,
        });
    }

    /// Presses `keys` in order and releases them in reverse (a shortcut).
    pub fn combo(&mut self, keys: &[u16], send: &mut dyn FnMut(InputEvent)) {
        for k in keys {
            send(InputEvent::Key {
                hid_usage: *k,
                down: true,
            });
        }
        for k in keys.iter().rev() {
            send(InputEvent::Key {
                hid_usage: *k,
                down: false,
            });
        }
    }

    fn map_modifier(&self, usage: u16) -> u16 {
        if !self.swap {
            return usage;
        }
        match usage {
            hid::LEFT_GUI => hid::LEFT_CTRL,
            hid::RIGHT_GUI => hid::RIGHT_CTRL,
            hid::LEFT_CTRL => hid::LEFT_GUI,
            hid::RIGHT_CTRL => hid::RIGHT_GUI,
            u => u,
        }
    }

    /// Lets go of everything on the host (focus lost, control turned off,
    /// session closing).
    pub fn release_all(&mut self, send: &mut dyn FnMut(InputEvent)) {
        self.keys.clear();
        self.buttons.clear();
        send(InputEvent::ReleaseAll);
    }
}

fn mouse_button(b: PointerButton) -> Option<MouseButton> {
    Some(match b {
        PointerButton::Primary => MouseButton::Left,
        PointerButton::Secondary => MouseButton::Right,
        PointerButton::Middle => MouseButton::Middle,
        PointerButton::Extra1 => MouseButton::Back,
        PointerButton::Extra2 => MouseButton::Forward,
    })
}

/// egui's key (from the physical key position) to a HID usage.
pub fn key_to_hid(key: Key) -> Option<u16> {
    use Key::*;
    const LETTERS: [Key; 26] = [
        A, B, C, D, E, F, G, H, I, J, K, L, M, N, O, P, Q, R, S, T, U, V, W, X, Y, Z,
    ];
    const DIGITS: [Key; 10] = [Num1, Num2, Num3, Num4, Num5, Num6, Num7, Num8, Num9, Num0];
    const FKEYS: [Key; 24] = [
        F1, F2, F3, F4, F5, F6, F7, F8, F9, F10, F11, F12, F13, F14, F15, F16, F17, F18, F19, F20,
        F21, F22, F23, F24,
    ];
    if let Some(i) = LETTERS.iter().position(|k| *k == key) {
        return Some(hid::A + i as u16);
    }
    if let Some(i) = DIGITS.iter().position(|k| *k == key) {
        return Some(hid::DIGIT_1 + i as u16);
    }
    if let Some(i) = FKEYS.iter().position(|k| *k == key) {
        return Some(if i < 12 {
            hid::F1 + i as u16
        } else {
            hid::F13 + (i - 12) as u16
        });
    }
    Some(match key {
        Enter => hid::ENTER,
        Escape => hid::ESCAPE,
        Backspace => hid::BACKSPACE,
        Tab => hid::TAB,
        Space => hid::SPACE,
        Minus => hid::MINUS,
        Equals => hid::EQUAL,
        OpenBracket | OpenCurlyBracket => hid::BRACKET_LEFT,
        CloseBracket | CloseCurlyBracket => hid::BRACKET_RIGHT,
        Backslash | Pipe => hid::BACKSLASH,
        Semicolon | Colon => hid::SEMICOLON,
        Quote => hid::QUOTE,
        Backtick => hid::GRAVE,
        Comma => hid::COMMA,
        Period => hid::PERIOD,
        Slash | Questionmark => hid::SLASH,
        Exclamationmark => hid::DIGIT_1,
        // egui only produces Plus for the keypad's + key.
        Plus => hid::KP_PLUS,
        CapsLock => hid::CAPS_LOCK,
        PrintScreen => hid::PRINT_SCREEN,
        ScrollLock => hid::SCROLL_LOCK,
        Pause => hid::PAUSE,
        Insert => hid::INSERT,
        Home => hid::HOME,
        PageUp => hid::PAGE_UP,
        Delete => hid::DELETE,
        End => hid::END,
        PageDown => hid::PAGE_DOWN,
        ArrowRight => hid::ARROW_RIGHT,
        ArrowLeft => hid::ARROW_LEFT,
        ArrowDown => hid::ARROW_DOWN,
        ArrowUp => hid::ARROW_UP,
        NumLock => hid::NUM_LOCK,
        IntlBackslash => hid::INTL_BACKSLASH,
        Menu => hid::MENU,
        Help => hid::HELP,
        Cut => hid::CUT,
        Copy => hid::COPY,
        Paste => hid::PASTE,
        AudioVolumeMute => hid::MUTE,
        AudioVolumeUp => hid::VOLUME_UP,
        AudioVolumeDown => hid::VOLUME_DOWN,
        ControlLeft => hid::LEFT_CTRL,
        ShiftLeft => hid::LEFT_SHIFT,
        AltLeft => hid::LEFT_ALT,
        SuperLeft => hid::LEFT_GUI,
        ControlRight => hid::RIGHT_CTRL,
        ShiftRight => hid::RIGHT_SHIFT,
        AltRight => hid::RIGHT_ALT,
        SuperRight => hid::RIGHT_GUI,
        _ => return None,
    })
}

/// Shortcuts the client can't pass through (the local OS takes them), for
/// the session toolbar's Keys menu.
pub fn special_keys(host_os: Option<OsKind>) -> Vec<(&'static str, Vec<u16>)> {
    use hid::*;
    let windows = vec![
        ("Start menu (Windows key)", vec![LEFT_GUI]),
        ("Switch window (Alt+Tab)", vec![LEFT_ALT, TAB]),
        ("Close window (Alt+F4)", vec![LEFT_ALT, F1 + 3]),
        (
            "Task Manager (Ctrl+Shift+Esc)",
            vec![LEFT_CTRL, LEFT_SHIFT, ESCAPE],
        ),
        ("Show desktop (Win+D)", vec![LEFT_GUI, letter('d')]),
        ("Print Screen", vec![PRINT_SCREEN]),
    ];
    let mac = vec![
        ("Switch app (⌘Tab)", vec![LEFT_GUI, TAB]),
        ("Spotlight (⌘Space)", vec![LEFT_GUI, SPACE]),
        ("Mission Control (Ctrl+↑)", vec![LEFT_CTRL, ARROW_UP]),
        ("Force Quit (⌘⌥Esc)", vec![LEFT_GUI, LEFT_ALT, ESCAPE]),
        ("Screenshot (⌘⇧4)", vec![LEFT_GUI, LEFT_SHIFT, DIGIT_1 + 3]),
    ];
    match host_os {
        Some(OsKind::MacOs) => mac,
        Some(OsKind::Windows) => windows,
        _ => windows.into_iter().chain(mac).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_map_by_position() {
        assert_eq!(key_to_hid(Key::A), Some(hid::A));
        assert_eq!(key_to_hid(Key::Z), Some(hid::Z));
        assert_eq!(key_to_hid(Key::Num0), Some(hid::DIGIT_0));
        assert_eq!(key_to_hid(Key::F12), Some(hid::F12));
        assert_eq!(key_to_hid(Key::F13), Some(hid::F13));
        assert_eq!(key_to_hid(Key::F24), Some(hid::F24));
        assert_eq!(key_to_hid(Key::SuperLeft), Some(hid::LEFT_GUI));
    }

    #[test]
    fn command_and_control_swap_only_across_mac_and_pc() {
        let mac_client = cfg!(target_os = "macos");
        let pc = InputCapture::new(Some(OsKind::Windows), true);
        let mac = InputCapture::new(Some(OsKind::MacOs), true);
        assert_eq!(pc.swapped(), mac_client);
        assert_eq!(mac.swapped(), !mac_client);
        assert!(!InputCapture::new(Some(OsKind::Windows), false).swapped());
        assert!(!InputCapture::new(None, true).swapped());
        let swapped = if mac_client { pc } else { mac };
        assert_eq!(swapped.map_modifier(hid::LEFT_GUI), hid::LEFT_CTRL);
        assert_eq!(swapped.map_modifier(hid::RIGHT_CTRL), hid::RIGHT_GUI);
        assert_eq!(swapped.map_modifier(hid::LEFT_SHIFT), hid::LEFT_SHIFT);
    }

    #[test]
    fn stray_releases_are_dropped_and_release_all_resets() {
        let mut c = InputCapture::new(None, false);
        let mut out = Vec::new();
        let mut send = |e| out.push(e);
        c.key(hid::letter('a'), false, &mut send);
        c.key(hid::letter('a'), true, &mut send);
        c.key(hid::letter('a'), true, &mut send);
        c.release_all(&mut send);
        c.key(hid::letter('a'), false, &mut send);
        assert_eq!(out.len(), 3, "{out:?}");
        assert!(matches!(out[2], InputEvent::ReleaseAll));
    }

    #[test]
    fn special_keys_follow_the_host() {
        assert!(
            special_keys(Some(OsKind::MacOs))
                .iter()
                .all(|(n, _)| !n.contains("Windows"))
        );
        assert!(
            special_keys(Some(OsKind::Windows))
                .iter()
                .any(|(n, _)| n.contains("Alt+Tab"))
        );
        assert!(special_keys(None).len() > special_keys(Some(OsKind::Windows)).len());
    }
}
