//! Text clipboard sync with the host.
//!
//! This Mac's (or PC's) clipboard goes to the host when the session starts,
//! whenever the window comes back to the front (you copied something in
//! another app), and right before a paste into the host. Text copied on the
//! host lands on the local clipboard straight away. Text travels with `\n`
//! line endings.

use eframe::egui::{self, Event};

use super::VideoSession;

#[derive(Default)]
pub struct ClipboardSync {
    clipboard: Option<arboard::Clipboard>,
    /// The text both sides already have, so nothing echoes back and forth.
    last: Option<String>,
    started: bool,
}

impl ClipboardSync {
    /// Call once per frame while streaming, before input is processed (so
    /// a paste's text reaches the host before the paste keystroke).
    pub fn frame(&mut self, ctx: &egui::Context, vs: &VideoSession) {
        if let Some(text) = vs.take_clipboard() {
            self.set_local(&text);
            self.last = Some(text);
        }
        let (focused, paste) = ctx.input(|i| {
            let mut focused = false;
            let mut paste = None;
            for e in &i.events {
                match e {
                    Event::WindowFocused(true) => focused = true,
                    Event::Paste(t) => paste = Some(t.clone()),
                    _ => {}
                }
            }
            (focused, paste)
        });
        if !self.started || focused {
            self.started = true;
            if let Some(text) = self.get_local() {
                self.push(vs, text);
            }
        }
        if let Some(text) = paste {
            self.push(vs, text);
        }
    }

    fn push(&mut self, vs: &VideoSession, text: String) {
        let text = text.replace("\r\n", "\n");
        if text.is_empty() || self.last.as_ref() == Some(&text) {
            return;
        }
        vs.send_clipboard(text.clone());
        self.last = Some(text);
    }

    fn open(&mut self) -> Option<&mut arboard::Clipboard> {
        if self.clipboard.is_none() {
            match arboard::Clipboard::new() {
                Ok(c) => self.clipboard = Some(c),
                Err(e) => log::debug!("clipboard: {e}"),
            }
        }
        self.clipboard.as_mut()
    }

    fn get_local(&mut self) -> Option<String> {
        match self.open()?.get_text() {
            Ok(t) => Some(t.replace("\r\n", "\n")),
            Err(arboard::Error::ContentNotAvailable) => None,
            Err(e) => {
                log::debug!("clipboard: {e}");
                self.clipboard = None;
                None
            }
        }
    }

    fn set_local(&mut self, text: &str) {
        let text = if cfg!(windows) {
            text.replace('\n', "\r\n")
        } else {
            text.to_string()
        };
        if let Some(c) = self.open()
            && let Err(e) = c.set_text(text)
        {
            log::debug!("clipboard: {e}");
            self.clipboard = None;
        }
    }
}
