//! The host's clipboard for [`hopper_stream::host::Clipboard`], via arboard.
//! Text travels with `\n` line endings; Windows gets `\r\n` back.

use hopper_stream::host::Clipboard;

#[derive(Default)]
pub struct SystemClipboard {
    /// Opened lazily and reopened after an error (another program may hold
    /// the clipboard for a moment).
    inner: Option<arboard::Clipboard>,
    warned: bool,
}

impl SystemClipboard {
    fn with<T>(
        &mut self,
        f: impl FnOnce(&mut arboard::Clipboard) -> Result<T, arboard::Error>,
    ) -> Option<T> {
        if self.inner.is_none() {
            match arboard::Clipboard::new() {
                Ok(c) => self.inner = Some(c),
                Err(e) => {
                    if !self.warned {
                        self.warned = true;
                        log::warn!("clipboard unavailable: {e}");
                    }
                    return None;
                }
            }
        }
        match f(self.inner.as_mut()?) {
            Ok(v) => Some(v),
            // Normal: the clipboard holds an image or nothing.
            Err(arboard::Error::ContentNotAvailable) => None,
            Err(e) => {
                log::debug!("clipboard: {e}");
                self.inner = None;
                None
            }
        }
    }
}

impl Clipboard for SystemClipboard {
    fn get(&mut self) -> Option<String> {
        self.with(|c| c.get_text()).map(|t| to_wire(&t))
    }

    fn set(&mut self, text: &str) {
        let text = from_wire(text);
        self.with(|c| c.set_text(text));
    }
}

pub fn system() -> Option<Box<dyn Clipboard>> {
    Some(Box::new(SystemClipboard::default()))
}

fn to_wire(text: &str) -> String {
    text.replace("\r\n", "\n")
}

fn from_wire(text: &str) -> String {
    if cfg!(windows) {
        to_wire(text).replace('\n', "\r\n")
    } else {
        text.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_endings() {
        assert_eq!(to_wire("a\r\nb\nc"), "a\nb\nc");
        let back = from_wire("a\nb\r\nc");
        if cfg!(windows) {
            assert_eq!(back, "a\r\nb\r\nc");
        } else {
            assert_eq!(back, "a\nb\r\nc");
        }
    }
}
