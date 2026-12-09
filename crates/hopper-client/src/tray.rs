//! The menu bar icon (macOS) and notification area icon (Windows). It keeps
//! Hopper reachable while the window is hidden for hosting, shows who is
//! connected, and has the few things you'd want without opening the window.
//!
//! Not on Linux: the tray crate needs GTK there, and the Linux build is only
//! for development.

pub const SUPPORTED: bool = cfg!(any(target_os = "macos", windows));

/// What the icon and its menu show.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TrayState {
    /// Hosting is switched on.
    pub hosting: bool,
    /// One line about the host ("Hosting as pc", "Starting host…", ...).
    pub status: String,
    /// The connected client's name, if someone is connected.
    pub viewer: Option<String>,
}

/// Something picked in the tray menu or a click on the icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
pub enum TrayAction {
    ShowWindow,
    ToggleHosting,
    Disconnect,
    Quit,
}

#[cfg(any(target_os = "macos", windows))]
mod imp {
    use std::sync::mpsc;

    use eframe::egui;
    use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{
        Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
    };

    use super::{TrayAction, TrayState};

    pub struct Tray {
        icon: TrayIcon,
        status: MenuItem,
        viewer: MenuItem,
        disconnect: MenuItem,
        hosting: CheckMenuItem,
        rx: mpsc::Receiver<TrayAction>,
        shown: Option<TrayState>,
    }

    impl Tray {
        /// Must run on the main thread once the event loop is up (eframe's
        /// app constructor is fine).
        pub fn new(ctx: &egui::Context) -> Result<Tray, String> {
            let open = MenuItem::new("Open Hopper", true, None);
            let status = MenuItem::new("Not hosting", false, None);
            let viewer = MenuItem::new("Nobody connected", false, None);
            let disconnect = MenuItem::new("Disconnect them", false, None);
            let hosting =
                CheckMenuItem::new("Let my other machines control this one", true, false, None);
            let quit = MenuItem::new("Quit Hopper", true, None);
            let menu = Menu::new();
            menu.append_items(&[
                &open,
                &PredefinedMenuItem::separator(),
                &status,
                &viewer,
                &disconnect,
                &PredefinedMenuItem::separator(),
                &hosting,
                &PredefinedMenuItem::separator(),
                &quit,
            ])
            .map_err(|e| e.to_string())?;
            let ids = vec![
                (open.id().clone(), TrayAction::ShowWindow),
                (disconnect.id().clone(), TrayAction::Disconnect),
                (hosting.id().clone(), TrayAction::ToggleHosting),
                (quit.id().clone(), TrayAction::Quit),
            ];

            let (tx, rx) = mpsc::channel();
            {
                let (tx, ctx, ids) = (tx.clone(), ctx.clone(), ids.clone());
                MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |e: MenuEvent| {
                    if let Some((_, a)) = ids.iter().find(|(id, _)| *id == e.id) {
                        let _ = tx.send(*a);
                        ctx.request_repaint();
                    }
                })));
            }
            {
                let ctx = ctx.clone();
                TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| {
                    // macOS opens the menu on any click. On Windows the menu is on
                    // the right button and a left click opens the window.
                    let left_click = matches!(
                        e,
                        TrayIconEvent::Click {
                            button: MouseButton::Left,
                            button_state: MouseButtonState::Up,
                            ..
                        }
                    );
                    let open = (left_click && cfg!(windows))
                        || matches!(e, TrayIconEvent::DoubleClick { .. });
                    if open {
                        let _ = tx.send(TrayAction::ShowWindow);
                        ctx.request_repaint();
                    }
                }));
            }

            let builder = TrayIconBuilder::new()
                .with_menu(Box::new(menu))
                .with_tooltip("Hopper");
            #[cfg(target_os = "macos")]
            let builder = builder
                .with_icon_templated(icon(false)?)
                .with_menu_on_left_click(true);
            #[cfg(windows)]
            let builder = builder
                .with_icon(icon(false)?)
                .with_menu_on_left_click(false);
            let icon = builder.build().map_err(|e| e.to_string())?;
            Ok(Tray {
                icon,
                status,
                viewer,
                disconnect,
                hosting,
                rx,
                shown: None,
            })
        }

        pub fn poll(&self) -> Vec<TrayAction> {
            self.rx.try_iter().collect()
        }

        /// Updates the icon and menu if anything changed.
        pub fn show(&mut self, state: &TrayState) {
            if self.shown.as_ref() == Some(state) {
                return;
            }
            let before = self.shown.replace(state.clone()).unwrap_or_default();
            self.status.set_text(&state.status);
            self.hosting.set_checked(state.hosting);
            match &state.viewer {
                Some(name) => {
                    self.viewer.set_text(format!("{name} is connected"));
                    self.disconnect.set_text(format!("Disconnect {name}"));
                }
                None => {
                    self.viewer.set_text("Nobody connected");
                    self.disconnect.set_text("Disconnect");
                }
            }
            self.disconnect.set_enabled(state.viewer.is_some());
            let tip = match &state.viewer {
                Some(name) => format!("Hopper: {name} is connected"),
                None => format!("Hopper: {}", state.status),
            };
            let _ = self.icon.set_tooltip(Some(tip));
            if before.viewer.is_some() != state.viewer.is_some() {
                match icon(state.viewer.is_some()) {
                    Ok(i) => {
                        #[cfg(target_os = "macos")]
                        let _ = self.icon.set_icon_templated(Some(i));
                        #[cfg(windows)]
                        let _ = self.icon.set_icon(Some(i));
                    }
                    Err(e) => log::warn!("tray icon: {e}"),
                }
            }
        }
    }

    /// The idle or "someone is connected" icon.
    fn icon(active: bool) -> Result<Icon, String> {
        let data = eframe::icon_data::from_png_bytes(super::icon_png(active))
            .map_err(|e| e.to_string())?;
        #[cfg_attr(target_os = "macos", allow(unused_mut))]
        let mut rgba = data.rgba;
        #[cfg(windows)]
        if active {
            super::add_badge(&mut rgba, data.width, data.height);
        }
        #[cfg(target_os = "macos")]
        return Icon::from_rgba_with_scale(rgba, data.width, data.height, 2.0)
            .map_err(|e| e.to_string());
        #[cfg(windows)]
        return Icon::from_rgba(rgba, data.width, data.height).map_err(|e| e.to_string());
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod imp {
    use eframe::egui;

    use super::{TrayAction, TrayState};

    pub struct Tray;

    impl Tray {
        pub fn new(_: &egui::Context) -> Result<Tray, String> {
            Err("no tray icon on this OS".into())
        }
        pub fn poll(&self) -> Vec<TrayAction> {
            Vec::new()
        }
        pub fn show(&mut self, _: &TrayState) {}
    }
}

pub use imp::Tray;

/// macOS: black-on-transparent template images the menu bar tints (36 px for
/// an 18 pt Retina menu bar). Windows: the colour app icon.
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
fn icon_png(active: bool) -> &'static [u8] {
    #[cfg(target_os = "macos")]
    return if active {
        include_bytes!("../../../assets/icon/menubar/active-36.png")
    } else {
        include_bytes!("../../../assets/icon/menubar/idle-36.png")
    };
    #[cfg(not(target_os = "macos"))]
    {
        let _ = active;
        include_bytes!("../../../assets/icon/png/hopper-32.png")
    }
}

/// Paints a green dot with a white rim in the bottom-right corner: someone is
/// connected.
#[cfg_attr(not(windows), allow(dead_code))]
fn add_badge(rgba: &mut [u8], width: u32, height: u32) {
    let r = width.min(height) as f32 * 0.22;
    let (cx, cy) = (width as f32 - r - 0.5, height as f32 - r - 0.5);
    for y in 0..height {
        for x in 0..width {
            let d = ((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)).sqrt();
            let px = &mut rgba[((y * width + x) * 4) as usize..][..4];
            if d <= r - 1.5 {
                px.copy_from_slice(&[0x2f, 0xa8, 0x4f, 0xff]);
            } else if d <= r {
                px.copy_from_slice(&[0xff, 0xff, 0xff, 0xff]);
            }
        }
    }
}

/// macOS: with the window hidden Hopper lives in the menu bar only, so drop
/// the Dock icon; bring it back with the window. Elsewhere nothing to do (a
/// hidden window has no taskbar button already).
pub fn set_dock_icon(visible: bool) {
    #[cfg(target_os = "macos")]
    {
        use objc2::MainThreadMarker;
        use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let app = NSApplication::sharedApplication(mtm);
        let policy = if visible {
            NSApplicationActivationPolicy::Regular
        } else {
            NSApplicationActivationPolicy::Accessory
        };
        app.setActivationPolicy(policy);
        if visible {
            #[allow(deprecated)]
            app.activateIgnoringOtherApps(true);
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = visible;
}

#[cfg(test)]
mod tests {
    #[test]
    fn icons_decode_and_badge_fits() {
        for active in [false, true] {
            let mut icon = eframe::icon_data::from_png_bytes(super::icon_png(active)).unwrap();
            assert!(icon.width >= 16 && icon.width == icon.height);
            super::add_badge(&mut icon.rgba, icon.width, icon.height);
            // The dot's centre sits a little in from the bottom-right corner.
            let at = (icon.width * 4 / 5) as usize;
            let px = &icon.rgba[(at * icon.width as usize + at) * 4..][..4];
            assert_eq!(px, [0x2f, 0xa8, 0x4f, 0xff]);
        }
    }
}
