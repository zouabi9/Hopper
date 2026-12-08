//! CLI to trigger the wake relay, or send a magic packet directly when you're on the LAN.

use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, TcpStream, ToSocketAddrs};
use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, Subcommand};
use hopper_wake::protocol::{Request, Response};
use hopper_wake::wol::{self, MacAddr, WakeTarget};

#[derive(Parser)]
#[command(version, about = "Wake Hopper hosts through the wake relay")]
struct Args {
    /// Relay address: its MagicDNS name or Tailscale IP, with an optional :port.
    /// Can also be set with HOPPER_WAKE_RELAY.
    #[arg(short, long, env = "HOPPER_WAKE_RELAY", global = true)]
    relay: Option<String>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Ask the relay to wake a host by name.
    Wake { host: String },
    /// List the hosts the relay knows.
    List,
    /// Send a magic packet directly from this machine, without the relay (LAN only).
    Send {
        mac: MacAddr,
        #[arg(long, default_value = "255.255.255.255")]
        broadcast: Ipv4Addr,
        #[arg(long, default_value_t = 9)]
        port: u16,
    },
}

fn main() -> ExitCode {
    let args = Args::parse();
    let result = match args.cmd {
        Cmd::Send {
            mac,
            broadcast,
            port,
        } => wol::send(&WakeTarget {
            mac,
            broadcast,
            port,
            source: None,
        })
        .map(|dest| println!("sent wake packet for {mac} to {dest}"))
        .map_err(|e| e.to_string()),
        Cmd::Wake { host } => {
            ask(args.relay, Request::Wake { host }).map(|r| println!("{}", r.message))
        }
        Cmd::List => ask(args.relay, Request::List).map(|r| {
            for h in r.hosts {
                println!("{:<16} {}  {}", h.name, h.mac, h.note.unwrap_or_default());
            }
        }),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("hopper-wake: {e}");
            ExitCode::FAILURE
        }
    }
}

fn ask(relay: Option<String>, req: Request) -> Result<Response, String> {
    let relay = relay.ok_or("no relay given; pass --relay <name> or set HOPPER_WAKE_RELAY")?;
    let target = relay_target(&relay);
    let addr = target
        .to_socket_addrs()
        .map_err(|e| format!("resolving {target}: {e}"))?
        .next()
        .ok_or_else(|| format!("{target} has no address"))?;
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(5)).map_err(|e| {
        format!(
            "connecting to relay {target}: {e} (is the relay running and are you on the tailnet?)"
        )
    })?;
    s.set_read_timeout(Some(Duration::from_secs(10))).ok();
    let mut line = serde_json::to_string(&req).expect("request serializes");
    line.push('\n');
    s.write_all(line.as_bytes()).map_err(|e| e.to_string())?;
    let mut out = String::new();
    BufReader::new(s)
        .read_line(&mut out)
        .map_err(|e| format!("reading reply: {e}"))?;
    let resp: Response =
        serde_json::from_str(out.trim()).map_err(|e| format!("bad reply from relay: {e}"))?;
    if resp.ok {
        Ok(resp)
    } else {
        Err(format!("relay said: {}", resp.message))
    }
}

/// Adds the default port unless one is given. Accepts `name`, `name:port`, `100.x.y.z`,
/// `100.x.y.z:port`, a bare IPv6 address, or `[v6]:port`.
fn relay_target(relay: &str) -> String {
    let port = hopper_wake::DEFAULT_PORT;
    if relay.parse::<std::net::Ipv6Addr>().is_ok() {
        format!("[{relay}]:{port}")
    } else if relay.contains("]:") || (!relay.starts_with('[') && relay.contains(':')) {
        relay.to_string()
    } else {
        format!("{relay}:{port}")
    }
}

#[cfg(test)]
mod tests {
    use super::relay_target;

    #[test]
    fn relay_target_adds_default_port() {
        assert_eq!(relay_target("pi"), "pi:9009");
        assert_eq!(
            relay_target("pi.tail1234.ts.net:7000"),
            "pi.tail1234.ts.net:7000"
        );
        assert_eq!(relay_target("100.1.2.3"), "100.1.2.3:9009");
        assert_eq!(
            relay_target("fd7a:115c:a1e0::1"),
            "[fd7a:115c:a1e0::1]:9009"
        );
        assert_eq!(
            relay_target("[fd7a:115c:a1e0::1]:7000"),
            "[fd7a:115c:a1e0::1]:7000"
        );
    }
}
