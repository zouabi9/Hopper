//! Hopper client: lists your machines from Tailscale, wakes them through the
//! wake relay, and (from M1) opens remote desktop sessions.
//!
//! Run with `--demo` to try the UI with sample machines and no Tailscale.
//!
//! The app is also the host: Settings › "Let other machines control this
//! one" serves this screen while the app runs, and `hopper --host [options]`
//! does the same with no window (for an always-on machine like the Mac mini).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod backend;
mod demo;
mod instance;
mod login;
mod model;
mod settings;
mod tray;
mod video;
mod wake;

use eframe::egui;

fn main() -> eframe::Result {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    if std::env::args().nth(1).as_deref() == Some("--host") {
        headless_host();
    }
    let demo = std::env::args().any(|a| a == "--demo") || std::env::var_os("HOPPER_DEMO").is_some();
    // `--connect 100.x.y.z[:port]` opens a session straight away (handy for
    // testing against `hopper-host --test-pattern` or without the list).
    let connect = std::env::args()
        .skip_while(|a| a != "--connect")
        .nth(1)
        .map(|a| parse_addr(&a).unwrap_or_else(|e| panic!("--connect {a}: {e}")));
    // Opening Hopper again brings the running one forward.
    let primary = if demo || connect.is_some() {
        None
    } else {
        match instance::claim() {
            Some(p) => Some(p),
            None => {
                log::info!("Hopper is already running; showed its window");
                return Ok(());
            }
        }
    };
    // Started at login: only the tray icon until you open the window.
    let background = std::env::args().any(|a| a == login::BACKGROUND_ARG);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Hopper")
            .with_visible(!(background && tray::SUPPORTED))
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
        Box::new(move |cc| Ok(Box::new(app::HopperApp::new(cc, demo, connect, background, primary)))),
    )
}

/// `hopper --host [options]`: host with no window until Ctrl+C or a stop
/// signal. Never returns.
fn headless_host() -> ! {
    use hopper_host::service::{self, Parsed};
    let usage = "hopper --host: stream this machine's screen to Hopper on your tailnet, with no window";
    let config = match service::parse_args(std::env::args().skip(2)) {
        Ok(Parsed::Run(c)) => c,
        Ok(Parsed::Help) => {
            println!("{usage}\n\n{}", service::USAGE);
            std::process::exit(0);
        }
        Err(e) => {
            eprintln!("{e}\n\n{usage}\n\n{}", service::USAGE);
            std::process::exit(2);
        }
    };
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let stop = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    match rt.block_on(service::run(config, Default::default(), |_| {}, stop)) {
        Ok(()) => std::process::exit(0),
        Err(e) => {
            log::error!("{e}");
            std::process::exit(1);
        }
    }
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
