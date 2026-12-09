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
mod video;
mod wake;

use eframe::egui;

fn main() -> eframe::Result {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let demo = std::env::args().any(|a| a == "--demo") || std::env::var_os("HOPPER_DEMO").is_some();
    // `--connect 100.x.y.z[:port]` opens a session straight away (handy for
    // testing against `hopper-host --test-pattern` or without the list).
    let connect = std::env::args()
        .skip_while(|a| a != "--connect")
        .nth(1)
        .map(|a| parse_addr(&a).unwrap_or_else(|e| panic!("--connect {a}: {e}")));
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Hopper")
            .with_inner_size([720.0, 520.0])
            .with_min_inner_size([480.0, 360.0])
            .with_icon(window_icon()),
        wgpu_options: eframe::egui_wgpu::WgpuConfiguration {
            // Draw each video frame as soon as it is decoded instead of
            // waiting for the next vsync. egui only repaints on request, so
            // this costs nothing when idle, and it keeps a frame that lands
            // just after a vsync from being replaced by the next one before it
            // is ever shown. The compositor still keeps windowed output
            // tear-free.
            surface: eframe::egui_wgpu::SurfaceConfig {
                present_mode: eframe::egui_wgpu::wgpu::PresentMode::AutoNoVsync,
                desired_maximum_frame_latency: Some(2),
            },
            ..Default::default()
        },
        ..Default::default()
    };
    eframe::run_native(
        "Hopper",
        options,
        Box::new(move |cc| Ok(Box::new(app::HopperApp::new(cc, demo, connect)))),
    )
}

fn parse_addr(s: &str) -> Result<std::net::SocketAddr, String> {
    if let Ok(a) = s.parse() {
        return Ok(a);
    }
    s.parse::<std::net::IpAddr>()
        .map(|ip| std::net::SocketAddr::new(ip, hopper_proto::DEFAULT_PORT))
        .map_err(|e| e.to_string())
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
    fn connect_addresses() {
        assert_eq!(super::parse_addr("100.1.2.3").unwrap().port(), 9010);
        assert_eq!(super::parse_addr("100.1.2.3:7000").unwrap().port(), 7000);
        assert!(super::parse_addr("pc").is_err());
    }

    #[test]
    fn icon_decodes() {
        let icon = super::window_icon();
        assert_eq!((icon.width, icon.height), (256, 256));
    }
}
