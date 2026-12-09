//! Running the host: command-line options, the listener, and a handle that
//! runs it in the background. Used by the `hopper-host` binary and by the
//! `hopper` app, which hosts in-process when "Let other machines control
//! this one" is on (and headless with `hopper --host`).

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hopper_proto::{Codec, DEFAULT_PORT};
use hopper_stream::host::{AllowAll, Authorize, Source, Viewers};
use hopper_tailscale::{Authorizer, LocalClient, Policy};
use tokio::sync::oneshot;

use crate::session::HostPrefs;

pub const USAGE: &str = "\
Host options:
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

/// How the host runs.
#[derive(Debug, Clone, Copy)]
pub struct HostConfig {
    pub test_pattern: bool,
    pub port: u16,
    /// Display to capture on macOS.
    pub display: usize,
    pub allow_any: bool,
    pub bind: Option<IpAddr>,
    pub prefs: HostPrefs,
}

impl Default for HostConfig {
    fn default() -> Self {
        Self {
            test_pattern: false,
            port: DEFAULT_PORT,
            display: 0,
            allow_any: false,
            bind: None,
            prefs: HostPrefs::default(),
        }
    }
}

/// What [`parse_args`] found.
#[derive(Debug)]
pub enum Parsed {
    Run(HostConfig),
    Help,
}

/// Parses the host options in [`USAGE`].
pub fn parse_args(args: impl IntoIterator<Item = String>) -> Result<Parsed, String> {
    let mut a = HostConfig::default();
    let mut it = args.into_iter();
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
            "-h" | "--help" => return Ok(Parsed::Help),
            other => return Err(format!("unknown option {other}")),
        }
    }
    Ok(Parsed::Run(a))
}

/// Where the host is at, for the app's status line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostStatus {
    Starting,
    /// Waiting for clients.
    Listening { addr: SocketAddr, name: String },
    /// macOS hasn't given this app Screen Recording permission yet.
    NeedsPermission,
    /// Couldn't start (Tailscale not running, port taken, ...). The
    /// background host retries every few seconds.
    Failed(String),
    Stopped,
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

fn source(config: &HostConfig) -> Result<Arc<dyn Source>, String> {
    if config.test_pattern {
        #[cfg(feature = "software")]
        return Ok(Arc::new(crate::testpattern::TestPattern {
            prefs: config.prefs,
        }));
        #[cfg(not(feature = "software"))]
        return Err("this build has no test pattern (built without the `software` feature)".into());
    }
    #[cfg(target_os = "macos")]
    return Ok(Arc::new(crate::macos::stream::MacSource {
        display: config.display,
        prefs: config.prefs,
    }));
    #[cfg(windows)]
    return Ok(Arc::new(crate::win::stream::WinSource {
        prefs: config.prefs,
    }));
    #[cfg(not(any(target_os = "macos", windows)))]
    Err("screen streaming isn't available on this OS yet; try --test-pattern".into())
}

/// True if this OS can stream its screen (not just a test pattern).
pub const SCREEN_SUPPORTED: bool = cfg!(any(target_os = "macos", windows));

pub fn machine_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "this machine".into())
}

/// macOS asks for Screen Recording permission the first time; it only takes
/// effect after the app restarts.
fn check_permission(config: &HostConfig) -> bool {
    #[cfg(target_os = "macos")]
    if !config.test_pattern {
        return crate::macos::capture::ensure_permission();
    }
    let _ = config;
    true
}

/// Serves until `shutdown` finishes. `status` hears each change, and
/// `viewers` shows who is connected.
pub async fn run(
    config: HostConfig,
    viewers: Viewers,
    status: impl Fn(HostStatus),
    shutdown: impl Future<Output = ()>,
) -> Result<(), String> {
    status(HostStatus::Starting);
    #[cfg(windows)]
    {
        // Once per process: sessions come and go, the MTA has to stay.
        static MTA: std::sync::Once = std::sync::Once::new();
        MTA.call_once(crate::win::keep_mta_alive);
    }
    if !check_permission(&config) {
        status(HostStatus::NeedsPermission);
        return Err("Screen Recording permission is needed: allow Hopper in System Settings › \
                    Privacy & Security › Screen Recording, then reopen it"
            .into());
    }
    let source = source(&config)?;
    let (bind_ip, auth, name): (IpAddr, Arc<dyn Authorize>, String) = if config.allow_any {
        log::warn!("--allow-any: anyone who can reach this port can watch the screen");
        (
            config.bind.unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED)),
            Arc::new(AllowAll),
            machine_name(),
        )
    } else {
        let ts = LocalClient::discover()
            .map_err(|e| format!("{e}. Is Tailscale installed and running?"))?;
        let st = ts.status().await.map_err(|e| e.to_string())?;
        if st.backend_state != "Running" {
            return Err(format!(
                "Tailscale is {}; sign in and connect it first",
                st.backend_state
            ));
        }
        let ip = match config.bind {
            Some(ip) => ip,
            None => IpAddr::V4(
                hopper_tailscale::self_ipv4(&st)
                    .ok_or("Tailscale reports no IPv4 address for this machine")?,
            ),
        };
        let name = st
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

    let addr = SocketAddr::new(bind_ip, config.port);
    let endpoint =
        hopper_stream::quic::server(addr).map_err(|e| format!("listening on {addr}: {e}"))?;
    log::info!(
        "hopper host {} listening on {addr} (UDP) as {name}",
        env!("CARGO_PKG_VERSION")
    );
    status(HostStatus::Listening {
        addr,
        name: name.clone(),
    });
    tokio::select! {
        _ = hopper_stream::host::serve_with(endpoint.clone(), name, auth, source, viewers.clone()) => {}
        _ = shutdown => log::info!("host stopping"),
    }
    viewers.disconnect();
    endpoint.close(hopper_stream::close::DONE, b"host shutting down");
    // Let the close reach the client before the runtime goes away.
    tokio::time::sleep(Duration::from_millis(50)).await;
    Ok(())
}

/// Time between start attempts while the host can't start (for example
/// while Tailscale is still connecting after login).
const RETRY: Duration = Duration::from_secs(10);

/// A host running on its own thread and Tokio runtime. Dropping the handle
/// stops it.
pub struct HostHandle {
    status: Arc<Mutex<HostStatus>>,
    viewers: Viewers,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl HostHandle {
    /// Starts hosting in the background, retrying while it can't start.
    /// `changed` runs after every status change and when someone connects
    /// or leaves (the app repaints).
    pub fn start(config: HostConfig, changed: impl Fn() + Send + Sync + 'static) -> HostHandle {
        let changed = Arc::new(changed);
        let viewers = Viewers::default();
        {
            let changed = changed.clone();
            viewers.on_change(move || changed());
        }
        let status = Arc::new(Mutex::new(HostStatus::Starting));
        let (stop_tx, mut stop_rx) = oneshot::channel::<()>();
        let shared = status.clone();
        let run_viewers = viewers.clone();
        let thread = std::thread::Builder::new()
            .name("hopper-host".into())
            .spawn(move || {
                let set = |s: HostStatus| {
                    *shared.lock().expect("status lock") = s;
                    changed();
                };
                let rt = match tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(e) => return set(HostStatus::Failed(format!("tokio runtime: {e}"))),
                };
                rt.block_on(async {
                    loop {
                        let stopped = async {
                            let _ = (&mut stop_rx).await;
                        };
                        match run(config, run_viewers.clone(), &set, stopped).await {
                            Ok(()) => break,
                            Err(e) => {
                                log::warn!("host: {e}");
                                let permission = matches!(
                                    *shared.lock().expect("status lock"),
                                    HostStatus::NeedsPermission
                                );
                                if !permission {
                                    set(HostStatus::Failed(e));
                                }
                                tokio::select! {
                                    _ = tokio::time::sleep(RETRY) => {}
                                    _ = &mut stop_rx => break,
                                }
                            }
                        }
                    }
                });
                set(HostStatus::Stopped);
            })
            .expect("spawn host thread");
        HostHandle {
            status,
            viewers,
            stop: Some(stop_tx),
            thread: Some(thread),
        }
    }

    pub fn status(&self) -> HostStatus {
        self.status.lock().expect("status lock").clone()
    }

    /// Who is connected, and a way to end their session.
    pub fn viewers(&self) -> &Viewers {
        &self.viewers
    }

    /// Stops the host and waits for it to let go of its port.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        if let Some(tx) = self.stop.take() {
            let _ = tx.send(());
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for HostHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn parses_options() {
        let Parsed::Run(c) =
            parse_args(args("--test-pattern --port 7000 --fps 30 --bitrate 12.5 --hevc")).unwrap()
        else {
            panic!("expected Run")
        };
        assert!(c.test_pattern && !c.allow_any);
        assert_eq!(c.port, 7000);
        assert_eq!(c.prefs.fps, 30);
        assert_eq!(c.prefs.bitrate_bps, Some(12_500_000));
        assert_eq!(c.prefs.codec, Codec::Hevc);
        assert!(matches!(parse_args(args("--help")), Ok(Parsed::Help)));
        assert!(parse_args(args("--port")).is_err());
        assert!(parse_args(args("--nope")).is_err());
    }

    /// Start, serve the test pattern on loopback, stop: the port is free
    /// again afterwards so the app can turn hosting off and on.
    #[cfg(feature = "software")]
    #[test]
    fn handle_starts_and_stops() {
        let port = {
            let s = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
            s.local_addr().unwrap().port()
        };
        let config = HostConfig {
            test_pattern: true,
            allow_any: true,
            bind: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
            port,
            ..HostConfig::default()
        };
        for _ in 0..2 {
            let h = HostHandle::start(config, || {});
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while !matches!(h.status(), HostStatus::Listening { .. }) {
                assert!(std::time::Instant::now() < deadline, "{:?}", h.status());
                std::thread::sleep(Duration::from_millis(10));
            }
            h.stop();
        }
    }
}
