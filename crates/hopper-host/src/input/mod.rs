//! Keyboard and mouse from the client, put onto this machine.
//!
//! [`Injector`] keeps track of what the session is holding down, so a
//! dropped connection or a [`InputEvent::ReleaseAll`] never leaves a key or
//! button stuck, and hands each event to a platform [`Backend`]
//! (`SendInput` on Windows, `CGEvent` on macOS).

pub mod keymap;

use hopper_proto::{InputEvent, MouseButton};
use hopper_stream::host::Input;

/// The platform half: turn one event into OS input.
pub trait Backend: Send + 'static {
    /// `repeat` is true for a key that is already down (auto-repeat on the
    /// client).
    fn key(&mut self, hid_usage: u16, down: bool, repeat: bool);
    /// Absolute position on the streamed display, 0.0..=1.0 on each axis.
    fn move_to(&mut self, x: f32, y: f32);
    fn button(&mut self, button: MouseButton, down: bool);
    /// Lines; positive is up / right.
    fn scroll(&mut self, dx: f32, dy: f32);
}

pub struct Injector<B> {
    backend: B,
    keys: Vec<u16>,
    buttons: Vec<MouseButton>,
}

impl<B: Backend> Injector<B> {
    pub fn new(backend: B) -> Self {
        Self {
            backend,
            keys: Vec::new(),
            buttons: Vec::new(),
        }
    }
}

impl<B: Backend> Input for Injector<B> {
    fn event(&mut self, event: &InputEvent) {
        match *event {
            InputEvent::Key { hid_usage, down } => {
                let held = self.keys.contains(&hid_usage);
                if down {
                    if !held {
                        self.keys.push(hid_usage);
                    }
                    self.backend.key(hid_usage, true, held);
                } else if held {
                    self.keys.retain(|k| *k != hid_usage);
                    self.backend.key(hid_usage, false, false);
                }
                // A release for a key this session never pressed (e.g. the
                // client synthesised a full press) is dropped.
            }
            InputEvent::MouseMove { x, y } => {
                if x.is_finite() && y.is_finite() {
                    self.backend.move_to(x.clamp(0.0, 1.0), y.clamp(0.0, 1.0));
                }
            }
            InputEvent::MouseButton { button, down } => {
                let held = self.buttons.contains(&button);
                if down && !held {
                    self.buttons.push(button);
                    self.backend.button(button, true);
                } else if !down && held {
                    self.buttons.retain(|b| *b != button);
                    self.backend.button(button, false);
                }
            }
            InputEvent::Scroll { dx, dy } => {
                if dx.is_finite() && dy.is_finite() && (dx != 0.0 || dy != 0.0) {
                    self.backend
                        .scroll(dx.clamp(-100.0, 100.0), dy.clamp(-100.0, 100.0));
                }
            }
            // Relative motion needs pointer lock on the client; not yet.
            InputEvent::MouseDelta { .. } => {}
            InputEvent::ReleaseAll => self.release_all(),
        }
    }

    fn release_all(&mut self) {
        for b in std::mem::take(&mut self.buttons) {
            self.backend.button(b, false);
        }
        // Modifiers last, so the other keys come up as plain keys.
        let mut keys = std::mem::take(&mut self.keys);
        keys.sort_by_key(|k| hopper_proto::hid::is_modifier(*k));
        for k in keys {
            self.backend.key(k, false, false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hopper_proto::hid;

    #[derive(Default)]
    struct Record(Vec<String>);

    impl Backend for Record {
        fn key(&mut self, hid_usage: u16, down: bool, repeat: bool) {
            self.0.push(format!("key {hid_usage:#x} {down} {repeat}"));
        }
        fn move_to(&mut self, x: f32, y: f32) {
            self.0.push(format!("move {x} {y}"));
        }
        fn button(&mut self, button: MouseButton, down: bool) {
            self.0.push(format!("button {button:?} {down}"));
        }
        fn scroll(&mut self, dx: f32, dy: f32) {
            self.0.push(format!("scroll {dx} {dy}"));
        }
    }

    fn key(hid_usage: u16, down: bool) -> InputEvent {
        InputEvent::Key { hid_usage, down }
    }

    #[test]
    fn repeats_are_flagged_and_stray_releases_dropped() {
        let mut i = Injector::new(Record::default());
        i.event(&key(hid::letter('a'), true));
        i.event(&key(hid::letter('a'), true));
        i.event(&key(hid::letter('a'), false));
        i.event(&key(hid::letter('a'), false));
        assert_eq!(
            i.backend.0,
            [
                "key 0x4 true false",
                "key 0x4 true true",
                "key 0x4 false false"
            ]
        );
    }

    #[test]
    fn release_all_lets_go_of_everything_modifiers_last() {
        let mut i = Injector::new(Record::default());
        i.event(&key(hid::LEFT_CTRL, true));
        i.event(&key(hid::letter('c'), true));
        i.event(&InputEvent::MouseButton {
            button: MouseButton::Left,
            down: true,
        });
        i.backend.0.clear();
        i.release_all();
        assert_eq!(
            i.backend.0,
            [
                "button Left false",
                "key 0x6 false false",
                "key 0xe0 false false"
            ]
        );
        i.backend.0.clear();
        i.release_all();
        assert!(i.backend.0.is_empty(), "nothing left to release");
    }

    #[test]
    fn positions_are_clamped_and_garbage_ignored() {
        let mut i = Injector::new(Record::default());
        i.event(&InputEvent::MouseMove { x: 1.5, y: -0.2 });
        i.event(&InputEvent::MouseMove {
            x: f32::NAN,
            y: 0.5,
        });
        i.event(&InputEvent::Scroll { dx: 0.0, dy: 0.0 });
        assert_eq!(i.backend.0, ["move 1 0"]);
    }
}
