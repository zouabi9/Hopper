//! Start Hopper when you log in, hidden in the menu bar / notification area.
//!
//! - macOS: a LaunchAgent at `~/Library/LaunchAgents/dev.hopper.Hopper.plist`.
//! - Windows: the `Hopper` value under
//!   `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
//!
//! Both point at the running executable with [`BACKGROUND_ARG`], so after
//! moving or rebuilding Hopper somewhere else, [`refresh`] fixes the path.

/// Passed when started at login: open hidden, with only the tray icon.
pub const BACKGROUND_ARG: &str = "--background";

pub const SUPPORTED: bool = cfg!(any(target_os = "macos", windows));

/// True if Hopper is set to start at login.
pub fn is_enabled() -> bool {
    imp::current().is_some()
}

/// Turns start-at-login on (for this executable) or off.
pub fn set(enabled: bool) -> Result<(), String> {
    if enabled {
        let exe = std::env::current_exe().map_err(|e| format!("finding Hopper's own path: {e}"))?;
        imp::install(&exe.to_string_lossy())
    } else {
        imp::remove()
    }
}

/// If start-at-login is on but points at another copy of Hopper, points it
/// at this one.
pub fn refresh() {
    let Some(registered) = imp::current() else {
        return;
    };
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let exe = exe.to_string_lossy().into_owned();
    if registered != exe
        && let Err(e) = imp::install(&exe)
    {
        log::warn!("updating start at login: {e}");
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::path::PathBuf;

    const LABEL: &str = "dev.hopper.Hopper";

    fn plist_path() -> Option<PathBuf> {
        std::env::var_os("HOME").map(|h| {
            PathBuf::from(h)
                .join("Library/LaunchAgents")
                .join(format!("{LABEL}.plist"))
        })
    }

    /// The executable the agent starts, if it's installed.
    pub fn current() -> Option<String> {
        let text = std::fs::read_to_string(plist_path()?).ok()?;
        super::plist_program(&text)
    }

    pub fn install(exe: &str) -> Result<(), String> {
        let path = plist_path().ok_or("HOME is not set")?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
        }
        // launchd reads the file at the next login; nothing to load now, as
        // Hopper is already running.
        std::fs::write(&path, super::plist(LABEL, exe))
            .map_err(|e| format!("writing {}: {e}", path.display()))
    }

    pub fn remove() -> Result<(), String> {
        let Some(path) = plist_path() else {
            return Ok(());
        };
        match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(format!("removing {}: {e}", path.display()))
            }
            _ => Ok(()),
        }
    }
}

#[cfg(windows)]
mod imp {
    use windows_registry::CURRENT_USER;

    const KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const VALUE: &str = "Hopper";

    pub fn current() -> Option<String> {
        let cmd = CURRENT_USER.open(KEY).ok()?.get_string(VALUE).ok()?;
        super::run_program(&cmd)
    }

    pub fn install(exe: &str) -> Result<(), String> {
        CURRENT_USER
            .create(KEY)
            .and_then(|k| k.set_string(VALUE, format!("\"{exe}\" {}", super::BACKGROUND_ARG)))
            .map_err(|e| format!("writing the Run key: {e}"))
    }

    pub fn remove() -> Result<(), String> {
        match CURRENT_USER.create(KEY).and_then(|k| k.remove_value(VALUE)) {
            Ok(()) => Ok(()),
            // Already gone.
            Err(e) if e.code().0 as u32 == 0x8007_0002 => Ok(()),
            Err(e) => Err(format!("removing the Run value: {e}")),
        }
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod imp {
    pub fn current() -> Option<String> {
        None
    }
    pub fn install(_: &str) -> Result<(), String> {
        Err("starting at login isn't supported on this OS".into())
    }
    pub fn remove() -> Result<(), String> {
        Ok(())
    }
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// A LaunchAgent that starts `exe --background` at login. Not KeepAlive:
/// quitting Hopper should keep it quit.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn plist(label: &str, exe: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{label}</string>
    <key>ProgramArguments</key>
    <array>
        <string>{}</string>
        <string>{BACKGROUND_ARG}</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>ProcessType</key>
    <string>Interactive</string>
</dict>
</plist>
"#,
        xml_escape(exe)
    )
}

/// The first `<string>` in `ProgramArguments`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn plist_program(text: &str) -> Option<String> {
    let args = &text[text.find("<key>ProgramArguments</key>")?..];
    let start = args.find("<string>")? + "<string>".len();
    let end = start + args[start..].find("</string>")?;
    Some(
        args[start..end]
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&amp;", "&"),
    )
}

/// The program in a Run value: `"C:\path\hopper.exe" --background`.
#[cfg_attr(not(windows), allow(dead_code))]
fn run_program(cmd: &str) -> Option<String> {
    let cmd = cmd.trim();
    match cmd.strip_prefix('"') {
        Some(rest) => rest.split('"').next().map(str::to_string),
        None => cmd.split_whitespace().next().map(str::to_string),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plist_round_trip() {
        let exe = "/Users/me/Hopper & Co/target/release/hopper";
        let p = plist("dev.hopper.Hopper", exe);
        assert!(p.contains("<string>--background</string>"));
        assert!(p.contains("&amp; Co"));
        assert_eq!(plist_program(&p).as_deref(), Some(exe));
    }

    #[test]
    fn run_value_program() {
        assert_eq!(
            run_program(r#""C:\Users\me\Downloads\remote\hopper.exe" --background"#).as_deref(),
            Some(r"C:\Users\me\Downloads\remote\hopper.exe")
        );
        assert_eq!(
            run_program(r"C:\hopper.exe --background").as_deref(),
            Some(r"C:\hopper.exe")
        );
    }
}
