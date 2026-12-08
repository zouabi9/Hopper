//! Hopper client: lists your machines from Tailscale, wakes them through the
//! wake relay, and (from M1) opens remote desktop sessions.
//!
//! Run with `--demo` to try the UI with sample machines and no Tailscale.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod backend;
mod demo;
mod model;
mod settings;
mod wake;

use eframe::egui;

fn main() -> eframe::Result {
    let demo = std::env::args().any(|a| a == "--demo") || std::env::var_os("HOPPER_DEMO").is_some();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Hopper")
            .with_inner_size([720.0, 520.0])
            .with_min_inner_size([480.0, 360.0])
            .with_icon(window_icon()),
        ..Default::default()
    };
    eframe::run_native(
        "Hopper",
        options,
        Box::new(move |cc| Ok(Box::new(app::HopperApp::new(cc, demo)))),
    )
}

/// The window and taskbar/Dock icon (on macOS the app bundle's .icns wins
/// once Hopper ships as a bundle).
fn window_icon() -> egui::IconData {
    #[cfg(target_os = "macos")]
    const PNG: &[u8] = include_bytes!("../../../assets/icon/macos/hopper-256.png");
    #[cfg(not(target_os = "macos"))]
    const PNG: &[u8] = include_bytes!("../../../assets/icon/png/hopper-256.png");
    eframe::icon_data::from_png_bytes(PNG).expect("bundled icon is a valid PNG")
}

#[cfg(test)]
mod tests {
    #[test]
    fn icon_decodes() {
        let icon = super::window_icon();
        assert_eq!((icon.width, icon.height), (256, 256));
    }
}
