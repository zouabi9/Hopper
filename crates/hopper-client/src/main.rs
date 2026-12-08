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
            .with_min_inner_size([480.0, 360.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Hopper",
        options,
        Box::new(move |cc| Ok(Box::new(app::HopperApp::new(cc, demo)))),
    )
}
