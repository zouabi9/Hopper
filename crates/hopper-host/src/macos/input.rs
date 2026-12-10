//! Input injection with Core Graphics events.
//!
//! macOS only delivers posted events once the program running hopper-host
//! (e.g. Terminal) is allowed under System Settings > Privacy & Security >
//! Accessibility. Without it they are silently dropped, so the session
//! start checks and asks.

use std::time::{Duration, Instant};

use hopper_proto::{MouseButton, hid};
use objc2_core_foundation::{CFRetained, CGPoint};
use objc2_core_graphics::{
    CGDisplayBounds, CGEvent, CGEventField, CGEventFlags, CGEventSource, CGEventSourceStateID,
    CGEventTapLocation, CGEventType, CGMouseButton, CGPreflightPostEventAccess,
    CGRequestPostEventAccess, CGScrollEventUnit,
};

use crate::input::keymap::hid_to_mac;
use crate::input::{Backend, Injector};

/// Pixels per protocol "line" (about one wheel notch on Windows).
const PIXELS_PER_LINE: f32 = 50.0;
/// Clicks closer than this (in time and points) count as a double click.
const DOUBLE_CLICK: Duration = Duration::from_millis(500);
const DOUBLE_CLICK_DISTANCE: f64 = 5.0;

/// Whether posted events will be delivered. Asks once (macOS shows its
/// prompt) and explains in the log if not.
pub fn ensure_permission() -> bool {
    if CGPreflightPostEventAccess() {
        return true;
    }
    CGRequestPostEventAccess();
    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "hopper".into());
    log::warn!(
        "this Mac hasn't allowed Hopper to control the keyboard and mouse, so the session is \
         view-only. On the host, open System Settings > Privacy & Security > Accessibility and \
         allow {exe}, or the app that started it if it was launched from a terminal (Terminal, \
         the Claude app, ...), then reconnect. Run it from a LaunchAgent \
         (crates/hopper-client/contrib/dev.hopper.host.plist) so the permission belongs to Hopper \
         itself."
    );
    false
}

pub fn injector(display_id: u32) -> Injector<CgBackend> {
    Injector::new(CgBackend::new(display_id))
}

struct Source(Option<CFRetained<CGEventSource>>);
// SAFETY: CGEventSource is a CF object (thread-safe retain/release) and the
// backend uses it from one thread at a time.
unsafe impl Send for Source {}

pub struct CgBackend {
    source: Source,
    display: u32,
    pos: CGPoint,
    /// Left, right, other (middle/back/forward) held, for drag events.
    held: Vec<MouseButton>,
    /// Held modifier keys, as HID usages; the event flags derive from them.
    modifiers: Vec<u16>,
    last_click: Option<(MouseButton, Instant, CGPoint, i64)>,
    scroll_rest: (f32, f32),
}

impl CgBackend {
    fn new(display: u32) -> Self {
        let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState);
        // By default, posting suppresses the Mac's own mouse and keyboard
        // for a quarter second; someone sitting there should still work.
        CGEventSource::set_local_events_suppression_interval(source.as_deref(), 0.0);
        let b = CGDisplayBounds(display);
        Self {
            source: Source(source),
            display,
            pos: CGPoint::new(
                b.origin.x + b.size.width / 2.0,
                b.origin.y + b.size.height / 2.0,
            ),
            held: Vec::new(),
            modifiers: Vec::new(),
            last_click: None,
            scroll_rest: (0.0, 0.0),
        }
    }

    fn flags(&self) -> CGEventFlags {
        let mut f = CGEventFlags::empty();
        for m in &self.modifiers {
            f |= match *m {
                hid::LEFT_SHIFT | hid::RIGHT_SHIFT => CGEventFlags::MaskShift,
                hid::LEFT_CTRL | hid::RIGHT_CTRL => CGEventFlags::MaskControl,
                hid::LEFT_ALT | hid::RIGHT_ALT => CGEventFlags::MaskAlternate,
                hid::LEFT_GUI | hid::RIGHT_GUI => CGEventFlags::MaskCommand,
                _ => CGEventFlags::empty(),
            };
        }
        f
    }

    fn post(&self, ev: Option<CFRetained<CGEvent>>) {
        let Some(ev) = ev else {
            log::debug!("could not create a CGEvent");
            return;
        };
        CGEvent::set_flags(Some(&ev), self.flags());
        CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&ev));
    }

    fn mouse_event(&self, kind: CGEventType, button: CGMouseButton) -> Option<CFRetained<CGEvent>> {
        CGEvent::new_mouse_event(self.source.0.as_deref(), kind, self.pos, button)
    }
}

fn cg_button(b: MouseButton) -> CGMouseButton {
    match b {
        MouseButton::Left => CGMouseButton::Left,
        MouseButton::Right => CGMouseButton::Right,
        MouseButton::Middle => CGMouseButton::Center,
        MouseButton::Back => CGMouseButton(3),
        MouseButton::Forward => CGMouseButton(4),
    }
}

impl Backend for CgBackend {
    fn key(&mut self, hid_usage: u16, down: bool, repeat: bool) {
        let Some(code) = hid_to_mac(hid_usage) else {
            log::debug!("no Mac key for HID usage {hid_usage:#x}");
            return;
        };
        if hid::is_modifier(hid_usage) {
            self.modifiers.retain(|m| *m != hid_usage);
            if down {
                self.modifiers.push(hid_usage);
            }
        }
        let ev = CGEvent::new_keyboard_event(self.source.0.as_deref(), code, down);
        if repeat && let Some(ev) = ev.as_deref() {
            CGEvent::set_integer_value_field(Some(ev), CGEventField::KeyboardEventAutorepeat, 1);
        }
        self.post(ev);
    }

    fn move_to(&mut self, x: f32, y: f32) {
        let b = CGDisplayBounds(self.display);
        // Stay inside the display: its right/bottom edge is the next one's.
        self.pos = CGPoint::new(
            b.origin.x + (x as f64 * b.size.width).min(b.size.width - 1.0),
            b.origin.y + (y as f64 * b.size.height).min(b.size.height - 1.0),
        );
        let (kind, button) = match self.held.first() {
            None => (CGEventType::MouseMoved, CGMouseButton::Left),
            Some(MouseButton::Left) => (CGEventType::LeftMouseDragged, CGMouseButton::Left),
            Some(MouseButton::Right) => (CGEventType::RightMouseDragged, CGMouseButton::Right),
            Some(other) => (CGEventType::OtherMouseDragged, cg_button(*other)),
        };
        self.post(self.mouse_event(kind, button));
    }

    fn button(&mut self, button: MouseButton, down: bool) {
        let kind = match (button, down) {
            (MouseButton::Left, true) => CGEventType::LeftMouseDown,
            (MouseButton::Left, false) => CGEventType::LeftMouseUp,
            (MouseButton::Right, true) => CGEventType::RightMouseDown,
            (MouseButton::Right, false) => CGEventType::RightMouseUp,
            (_, true) => CGEventType::OtherMouseDown,
            (_, false) => CGEventType::OtherMouseUp,
        };
        // Apps only see a double click if the event says so.
        let clicks = if down {
            let now = Instant::now();
            let n = match self.last_click {
                Some((b, at, p, n))
                    if b == button
                        && now.duration_since(at) < DOUBLE_CLICK
                        && (p.x - self.pos.x).abs() < DOUBLE_CLICK_DISTANCE
                        && (p.y - self.pos.y).abs() < DOUBLE_CLICK_DISTANCE =>
                {
                    n + 1
                }
                _ => 1,
            };
            self.last_click = Some((button, now, self.pos, n));
            self.held.push(button);
            n
        } else {
            self.held.retain(|b| *b != button);
            self.last_click
                .filter(|(b, ..)| *b == button)
                .map_or(1, |(.., n)| n)
        };
        let cg = cg_button(button);
        let ev = self.mouse_event(kind, cg);
        if let Some(ev) = ev.as_deref() {
            CGEvent::set_integer_value_field(Some(ev), CGEventField::MouseEventClickState, clicks);
            CGEvent::set_integer_value_field(
                Some(ev),
                CGEventField::MouseEventButtonNumber,
                cg.0 as i64,
            );
        }
        self.post(ev);
    }

    fn scroll(&mut self, dx: f32, dy: f32) {
        // Wheel 1 is vertical (positive = up); wheel 2 is horizontal with
        // positive = left, the opposite of the protocol.
        let (rx, ry) = &mut self.scroll_rest;
        *rx += dx * PIXELS_PER_LINE;
        *ry += dy * PIXELS_PER_LINE;
        let (px, py) = (rx.trunc() as i32, ry.trunc() as i32);
        *rx -= px as f32;
        *ry -= py as f32;
        if px == 0 && py == 0 {
            return;
        }
        let ev = CGEvent::new_scroll_wheel_event2(
            self.source.0.as_deref(),
            CGScrollEventUnit::Pixel,
            2,
            py,
            -px,
            0,
        );
        self.post(ev);
    }
}
