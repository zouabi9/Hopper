//! Wake relay daemon. Run it on an always-on device on the same LAN as the machines to wake.

use std::net::{IpAddr, SocketAddr, TcpListener};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use clap::Parser;
use hopper_wake::config::Config;
use hopper_wake::relay::{Relay, log};
use hopper_wake::tailscale::{TailscaleCli, is_tailscale_ip};

#[derive(Parser)]
#[command(
    version,
    about = "Hopper wake relay: sends Wake-on-LAN packets on request from your tailnet"
)]
struct Args {
    /// Config file.
    #[arg(short, long, default_value = "/etc/hopper/wake-relay.toml")]
    config: PathBuf,
    /// Check the config and Tailscale, print what would be served, and exit.
    #[arg(long)]
    check: bool,
}

fn main() -> ExitCode {
    match run(Args::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("hopper-wake-relay: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: Args) -> Result<(), String> {
    let cfg = Config::load(&args.config)?;
    let hosts = cfg.resolve_hosts()?;
    let ts = TailscaleCli {
        path: cfg.tailscale.clone(),
    };

    // At boot the relay can start before tailscaled has an address, so wait for it.
    let me = wait_for(|| ts.self_info(), "Tailscale")?;

    let listen_ip: IpAddr = match cfg.listen {
        Some(ip) => ip,
        None => me
            .ips
            .iter()
            .copied()
            .find(IpAddr::is_ipv4)
            .or_else(|| me.ips.first().copied())
            .ok_or("this device has no Tailscale address; is Tailscale up?")?,
    };
    if !is_tailscale_ip(listen_ip) {
        return Err(format!(
            "listen = {listen_ip} is not a Tailscale address; the relay only listens on the tailnet"
        ));
    }

    let allowed: Vec<String> = if cfg.allowed_users.is_empty() {
        match me.login.as_deref() {
            Some("tagged-devices") | None => {
                return Err("this device is tagged or has no Tailscale user, so set allowed_users in the config".into())
            }
            Some(login) => vec![login.to_string()],
        }
    } else {
        cfg.allowed_users.clone()
    };

    let addr = SocketAddr::new(listen_ip, cfg.port);
    log(&format!(
        "listening on {addr}; allowed users: {}",
        allowed.join(", ")
    ));
    for h in &hosts {
        log(&format!(
            "  {} {} -> {}:{}{}",
            h.name,
            h.target.mac,
            h.target.broadcast,
            h.target.port,
            h.note
                .as_deref()
                .map(|n| format!(" ({n})"))
                .unwrap_or_default()
        ));
    }
    if args.check {
        return Ok(());
    }

    // The tailnet address may exist slightly before the interface accepts binds.
    let listener = wait_for(
        || TcpListener::bind(addr).map_err(|e| format!("binding {addr}: {e}")),
        "the listen address",
    )?;
    let relay = Arc::new(Relay::new(hosts, allowed, Box::new(ts)));
    relay.serve(listener).map_err(|e| e.to_string())
}

/// Retries `f` for about a minute, for things that are not ready yet right after boot.
fn wait_for<T>(mut f: impl FnMut() -> Result<T, String>, what: &str) -> Result<T, String> {
    let mut last = String::new();
    for attempt in 0..30 {
        match f() {
            Ok(v) => return Ok(v),
            Err(e) => {
                if attempt == 0 {
                    log(&format!("waiting for {what}: {e}"));
                }
                last = e;
            }
        }
        thread::sleep(Duration::from_secs(2));
    }
    Err(last)
}
