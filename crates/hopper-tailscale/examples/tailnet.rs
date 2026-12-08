//! Prints the tailnet device list, or runs the host's WhoIs check on an address.
//!
//!     cargo run -p hopper-tailscale --example tailnet
//!     cargo run -p hopper-tailscale --example tailnet -- whois 100.101.1.11:50000

use hopper_tailscale::{Authorizer, LocalClient, Path, Policy, devices, self_ipv4};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = LocalClient::discover()?;
    eprintln!("LocalAPI: {:?}", client.endpoint());

    let args: Vec<String> = std::env::args().skip(1).collect();
    if let [cmd, addr] = args.as_slice()
        && cmd == "whois"
    {
        let auth = Authorizer::new(client, Policy::default());
        match auth.authorize(addr.parse()?).await? {
            Ok(peer) => println!(
                "ACCEPT {} ({}) from {} [{}]",
                peer.login_name, peer.display_name, peer.node_name, peer.os
            ),
            Err(denied) => println!("REJECT {denied}"),
        }
        return Ok(());
    }

    let status = client.status().await?;
    println!("Tailscale {} ({})", status.version, status.backend_state);
    if let Some(ip) = self_ipv4(&status) {
        println!("Host would listen on {ip}");
    }
    println!();
    for d in devices(&status) {
        let path = match &d.path {
            Path::Direct(a) => format!("direct {a}"),
            Path::PeerRelay(r) => format!("peer relay {r}"),
            Path::Derp(r) => format!("DERP {r}"),
            Path::Idle => "idle".into(),
        };
        println!(
            "{:<20} {:<8} {:<16} {:<8} {:<7} {:<24} {}",
            d.name,
            d.os_raw,
            d.connect_ip().map(|ip| ip.to_string()).unwrap_or_default(),
            if d.online { "online" } else { "offline" },
            if d.is_self {
                "(self)"
            } else if d.owned_by_me {
                "mine"
            } else {
                "other"
            },
            path,
            d.owner_login.unwrap_or_default(),
        );
    }
    Ok(())
}
