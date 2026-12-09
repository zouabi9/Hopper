//! Input injection with `SendInput`.
//!
//! Keys go in as scan codes, so the PC's own keyboard layout turns them into
//! characters exactly as for a local keyboard. The mouse moves in absolute
//! coordinates on the primary monitor (the one being streamed), which
//! `SendInput` scales as 0..=65535 independent of DPI.
//!
//! Windows limits what injected input can reach: not windows of programs
//! running as administrator (unless hopper-host is too), not the secure
//! desktop (UAC prompts, the lock screen), and never Ctrl+Alt+Del.

use hopper_proto::MouseButton;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MOUSE_EVENT_FLAGS,
    MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT,
    SendInput, VIRTUAL_KEY,
};

use crate::input::keymap::{WinKey, hid_to_windows};
use crate::input::{Backend, Injector};

/// One wheel notch.
const WHEEL_DELTA: f32 = 120.0;
const XBUTTON1: u32 = 1;
const XBUTTON2: u32 = 2;

pub fn injector() -> Injector<SendInputBackend> {
    Injector::new(SendInputBackend::default())
}

#[derive(Default)]
pub struct SendInputBackend {
    /// Fractions of a notch not sent yet (trackpads scroll in small steps).
    wheel_rest: (f32, f32),
    warned: bool,
}

impl SendInputBackend {
    fn send(&mut self, inputs: &[INPUT]) {
        // SAFETY: the slice holds fully initialised INPUT structs.
        let sent = unsafe { SendInput(inputs, size_of::<INPUT>() as i32) };
        if sent as usize != inputs.len() && !self.warned {
            self.warned = true;
            log::warn!(
                "Windows blocked injected input ({}). The focused window may belong to a program \
                 running as administrator, or a UAC prompt / lock screen is showing.",
                windows::core::Error::from_thread()
            );
        } else if sent as usize == inputs.len() {
            self.warned = false;
        }
    }

    fn mouse(&mut self, dx: i32, dy: i32, data: u32, flags: MOUSE_EVENT_FLAGS) {
        self.send(&[INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx,
                    dy,
                    mouseData: data,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }]);
    }
}

impl Backend for SendInputBackend {
    fn key(&mut self, hid_usage: u16, down: bool, _repeat: bool) {
        let Some(key) = hid_to_windows(hid_usage) else {
            log::debug!("no Windows key for HID usage {hid_usage:#x}");
            return;
        };
        let up = if down {
            KEYBD_EVENT_FLAGS(0)
        } else {
            KEYEVENTF_KEYUP
        };
        let ki = match key {
            WinKey::Scan { code, extended } => KEYBDINPUT {
                wVk: VIRTUAL_KEY(0),
                wScan: code,
                dwFlags: KEYEVENTF_SCANCODE
                    | up
                    | if extended {
                        KEYEVENTF_EXTENDEDKEY
                    } else {
                        KEYBD_EVENT_FLAGS(0)
                    },
                time: 0,
                dwExtraInfo: 0,
            },
            WinKey::Virtual(vk) => KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: 0,
                dwFlags: up,
                time: 0,
                dwExtraInfo: 0,
            },
        };
        self.send(&[INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki },
        }]);
    }

    fn move_to(&mut self, x: f32, y: f32) {
        let to = |v: f32| (v * 65535.0).round() as i32;
        self.mouse(to(x), to(y), 0, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE);
    }

    fn button(&mut self, button: MouseButton, down: bool) {
        let (flags, data) = match (button, down) {
            (MouseButton::Left, true) => (MOUSEEVENTF_LEFTDOWN, 0),
            (MouseButton::Left, false) => (MOUSEEVENTF_LEFTUP, 0),
            (MouseButton::Right, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
            (MouseButton::Right, false) => (MOUSEEVENTF_RIGHTUP, 0),
            (MouseButton::Middle, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
            (MouseButton::Middle, false) => (MOUSEEVENTF_MIDDLEUP, 0),
            (MouseButton::Back, true) => (MOUSEEVENTF_XDOWN, XBUTTON1),
            (MouseButton::Back, false) => (MOUSEEVENTF_XUP, XBUTTON1),
            (MouseButton::Forward, true) => (MOUSEEVENTF_XDOWN, XBUTTON2),
            (MouseButton::Forward, false) => (MOUSEEVENTF_XUP, XBUTTON2),
        };
        self.mouse(0, 0, data, flags);
    }

    fn scroll(&mut self, dx: f32, dy: f32) {
        // Positive wheel data is up (vertical) and right (horizontal), the
        // same as the protocol. Partial notches are fine for modern apps;
        // the remainder carries over so slow trackpad scrolls add up.
        let (rx, ry) = &mut self.wheel_rest;
        *rx += dx * WHEEL_DELTA;
        *ry += dy * WHEEL_DELTA;
        let (vx, vy) = (rx.trunc() as i32, ry.trunc() as i32);
        *rx -= vx as f32;
        *ry -= vy as f32;
        if vy != 0 {
            self.mouse(0, 0, vy as u32, MOUSEEVENTF_WHEEL);
        }
        if vx != 0 {
            self.mouse(0, 0, vx as u32, MOUSEEVENTF_HWHEEL);
        }
    }
}
