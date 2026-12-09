//! `hopper-host`: serves this machine's screen to Hopper clients on the
//! tailnet.
//!
//! ```text
//! hopper-host [--test-pattern] [--port 9010] [--fps 60] [--bitrate MBPS] [--hevc]
//!             [--display N] [--allow-any] [--bind ADDR]
//! ```

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;

use hopper_host::session::HostPrefs;
use hopper_proto::{Codec, DEFAULT_PORT};
use hopper_stream::host::{AllowAll, Authorize, Source};
use hopper_tailscale::{Authorizer, LocalClient, Policy};

const USAGE: &str = "\
hopper-host: stream this machine's screen to Hopper clients on your tailnet

Options:
  --test-pattern   Stream a moving test pattern instead of the screen
  --port N         UDP port to listen on (default 9010)
  --fps N          Frame rate cap (default 60; the client may ask for less)
  --bitrate MBPS   Video bitrate in Mbit/s (default: from resolution and fps)
  --hevc           Prefer HEVC (H.265) when the client supports it
  --display N      Display to capture on macOS (default 0, the main display)
  --allow-any      Skip the Tailscale WhoIs check and listen on all addresses.
                   For testing on a trusted LAN only.
  --bind ADDR      Listen on this IP instead of the Tailscale address
  -h, --help       Show this help

Set RUST_LOG=debug for more detail.";

struct Args {
    test_pattern: bool,
    port: u16,
    display: usize,
    allow_any: bool,
    bind: Option<IpAddr>,
    prefs: HostPrefs,
}

fn parse_args() -> Result<Args, String> {
    let mut a = Args {
        test_pattern: false,
        port: DEFAULT_PORT,
        display: 0,
        allow_any: false,
        bind: None,
        prefs: HostPrefs::default(),
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut value = |name: &str| it.next().ok_or_else(|| format!("{name} needs a value"));
        match arg.as_str() {
            "--test-pattern" => a.test_pattern = true,
            "--allow-any" => a.allow_any = true,
            "--hevc" => a.prefs.codec = Codec::Hevc,
            "--port" => {
                a.port = value("--port")?
                    .parse()
                    .map_err(|e| format!("--port: {e}"))?
            }
            "--fps" => a.prefs.fps = value("--fps")?.parse().map_err(|e| format!("--fps: {e}"))?,
            "--display" => {
                a.display = value("--display")?
                    .parse()
                    .map_err(|e| format!("--display: {e}"))?
            }
            "--bind" => {
                a.bind = Some(
                    value("--bind")?
                        .parse()
                        .map_err(|e| format!("--bind: {e}"))?,
                )
            }
            "--bitrate" => {
                let mbps: f64 = value("--bitrate")?
                    .parse()
                    .map_err(|e| format!("--bitrate: {e}"))?;
                a.prefs.bitrate_bps = Some((mbps * 1e6) as u32);
            }
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            other => return Err(format!("unknown option {other}\n\n{USAGE}")),
        }
    }
    let _ = a.display; // only used on macOS
    Ok(a)
}

/// Lets in only devices owned by this machine's Tailscale user.
struct TailscaleAuth(Authorizer);

impl Authorize for TailscaleAuth {
    fn authorize(
        &self,
        remote: SocketAddr,
    ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + '_>> {
        Box::pin(async move {
            match self.0.authorize(remote).await {
                Ok(Ok(peer)) => Ok(format!("{} on {}", peer.login_name, peer.node_name)),
                Ok(Err(denied)) => Err(denied.to_string()),
                Err(e) => Err(format!(
                    "could not check the connection with Tailscale: {e}"
                )),
            }
        })
    }
}

fn source(args: &Args) -> Result<Arc<dyn Source>, String> {
    if args.test_pattern {
        #[cfg(feature = "software")]
        return Ok(Arc::new(hopper_host::testpattern::TestPattern {
            prefs: args.prefs,
        }));
        #[cfg(not(feature = "software"))]
        return Err("this build has no test pattern (built without the `software` feature)".into());
    }
    #[cfg(target_os = "macos")]
    return Ok(Arc::new(hopper_host::macos::stream::MacSource {
        display: args.display,
        prefs: args.prefs,
    }));
    #[cfg(windows)]
    return Ok(Arc::new(hopper_host::win::stream::WinSource {
        prefs: args.prefs,
    }));
    #[cfg(not(any(target_os = "macos", windows)))]
    Err("screen streaming isn't available on this OS yet; try --test-pattern".into())
}

fn machine_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "this machine".into())
}

async fn run(args: Args) -> Result<(), String> {
    let source = source(&args)?;
    let (bind_ip, auth, name): (IpAddr, Arc<dyn Authorize>, String) = if args.allow_any {
        log::warn!("--allow-any: anyone who can reach this port can watch the screen");
        (
            args.bind.unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED)),
            Arc::new(AllowAll),
            machine_name(),
        )
    } else {
        let ts = LocalClient::discover()
            .map_err(|e| format!("{e}. Is Tailscale installed and running?"))?;
        let status = ts.status().await.map_err(|e| e.to_string())?;
        if status.backend_state != "Running" {
            return Err(format!(
                "Tailscale is {}; sign in and connect it first",
                status.backend_state
            ));
        }
        let ip = match args.bind {
            Some(ip) => ip,
            None => IpAddr::V4(
                hopper_tailscale::self_ipv4(&status)
                    .ok_or("Tailscale reports no IPv4 address for this machine")?,
            ),
        };
        let name = status
            .self_
            .as_ref()
            .map(|s| s.host_name.clone())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(machine_name);
        (
            ip,
            Arc::new(TailscaleAuth(Authorizer::new(ts, Policy::default()))),
            name,
        )
    };

    let addr = SocketAddr::new(bind_ip, args.port);
    let endpoint =
        hopper_stream::quic::server(addr).map_err(|e| format!("listening on {addr}: {e}"))?;
    log::info!(
        "hopper-host {} listening on {addr} (UDP) as {name}",
        env!("CARGO_PKG_VERSION")
    );
    tokio::select! {
        _ = hopper_stream::host::serve(endpoint.clone(), name, auth, source) => {}
        _ = tokio::signal::ctrl_c() => log::info!("stopping"),
    }
    endpoint.close(hopper_stream::close::DONE, b"host shutting down");
    Ok(())
}

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    #[cfg(windows)]
    hopper_host::win::keep_mta_alive();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    if let Err(e) = rt.block_on(run(args)) {
        log::error!("{e}");
        std::process::exit(1);
    }
}
