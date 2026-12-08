//! The relay server: accept, identify, authorize, wake.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::config::ResolvedHost;
use crate::protocol::{HostInfo, Request, Response, MAX_REQUEST};
use crate::tailscale::{is_tailscale_ip, Identify};
use crate::wol::{self, WakeTarget};

/// Connections handled at once; more are closed straight away.
const MAX_CONNECTIONS: usize = 16;
const IO_TIMEOUT: Duration = Duration::from_secs(5);
/// A second wake for the same host inside this window is answered but not re-sent.
const WAKE_COOLDOWN: Duration = Duration::from_secs(2);

/// Sends the packet. Swappable so tests don't need a LAN.
pub type Sender = dyn Fn(&WakeTarget) -> std::io::Result<SocketAddr> + Send + Sync;

pub struct Relay {
    hosts: Vec<ResolvedHost>,
    allowed_users: HashSet<String>,
    identify: Box<dyn Identify>,
    send: Box<Sender>,
    last_wake: Mutex<HashMap<String, Instant>>,
    active: AtomicUsize,
}

impl Relay {
    pub fn new(
        hosts: Vec<ResolvedHost>,
        allowed_users: impl IntoIterator<Item = String>,
        identify: Box<dyn Identify>,
    ) -> Self {
        Self::with_sender(hosts, allowed_users, identify, Box::new(wol::send))
    }

    pub fn with_sender(
        hosts: Vec<ResolvedHost>,
        allowed_users: impl IntoIterator<Item = String>,
        identify: Box<dyn Identify>,
        send: Box<Sender>,
    ) -> Self {
        Relay {
            hosts,
            allowed_users: allowed_users
                .into_iter()
                .map(|u| u.to_ascii_lowercase())
                .collect(),
            identify,
            send,
            last_wake: Mutex::new(HashMap::new()),
            active: AtomicUsize::new(0),
        }
    }

    /// Accepts connections forever, one short-lived thread per connection.
    pub fn serve(self: Arc<Self>, listener: TcpListener) -> std::io::Result<()> {
        for conn in listener.incoming() {
            let stream = match conn {
                Ok(s) => s,
                Err(e) => {
                    log(&format!("accept failed: {e}"));
                    continue;
                }
            };
            if self.active.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
                self.active.fetch_sub(1, Ordering::SeqCst);
                continue; // dropping the stream closes it
            }
            let relay = Arc::clone(&self);
            std::thread::spawn(move || {
                relay.handle(stream);
                relay.active.fetch_sub(1, Ordering::SeqCst);
            });
        }
        Ok(())
    }

    fn handle(&self, mut stream: TcpStream) {
        let peer = match stream.peer_addr() {
            Ok(p) => p,
            Err(_) => return,
        };
        let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
        let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
        let resp = self.respond(peer, &stream);
        let mut line = serde_json::to_string(&resp).expect("response serializes");
        line.push('\n');
        let _ = stream.write_all(line.as_bytes());
        let _ = stream.flush();
    }

    fn respond(&self, peer: SocketAddr, stream: &TcpStream) -> Response {
        // Identify the caller before reading anything they send.
        if !is_tailscale_ip(peer.ip()) {
            log(&format!("{peer}: refused, not a tailnet address"));
            return Response::err("not a tailnet address");
        }
        let caller = match self.identify.whois(peer) {
            Ok(c) => c,
            Err(e) => {
                log(&format!("{peer}: refused, whois failed: {e}"));
                return Response::err("could not identify caller");
            }
        };
        if !self
            .allowed_users
            .contains(&caller.login.to_ascii_lowercase())
        {
            log(&format!(
                "{peer} ({}, {}): refused, user not allowed",
                caller.node, caller.login
            ));
            return Response::err("not allowed");
        }

        let req = match read_request(stream) {
            Ok(r) => r,
            Err(e) => return Response::err(e),
        };
        let resp = self.process(req);
        log(&format!(
            "{peer} ({}, {}): {}",
            caller.node, caller.login, resp.message
        ));
        resp
    }

    /// Handles an already-authorized request.
    pub fn process(&self, req: Request) -> Response {
        match req {
            Request::List => {
                let mut r = Response::ok(format!("{} hosts", self.hosts.len()));
                r.hosts = self
                    .hosts
                    .iter()
                    .map(|h| HostInfo {
                        name: h.name.clone(),
                        mac: h.target.mac.to_string(),
                        note: h.note.clone(),
                    })
                    .collect();
                r
            }
            Request::Wake { host } => {
                let name = host.trim().to_ascii_lowercase();
                let Some(h) = self.hosts.iter().find(|h| h.name == name) else {
                    return Response::err(format!("unknown host {name:?}"));
                };
                {
                    let mut last = self.last_wake.lock().unwrap();
                    let now = Instant::now();
                    if last
                        .get(&name)
                        .is_some_and(|t| now.duration_since(*t) < WAKE_COOLDOWN)
                    {
                        return Response::ok(format!("wake for {name} already sent just now"));
                    }
                    last.insert(name.clone(), now);
                }
                match (self.send)(&h.target) {
                    Ok(dest) => Response::ok(format!(
                        "sent wake packet for {name} ({}) to {dest}",
                        h.target.mac
                    )),
                    Err(e) => Response::err(format!("sending wake packet for {name} failed: {e}")),
                }
            }
        }
    }
}

fn read_request(stream: &TcpStream) -> Result<Request, String> {
    let mut line = String::new();
    BufReader::new(stream.take(MAX_REQUEST as u64 + 1))
        .read_line(&mut line)
        .map_err(|e| format!("reading request: {e}"))?;
    if line.len() > MAX_REQUEST {
        return Err("request too long".into());
    }
    serde_json::from_str(line.trim()).map_err(|e| format!("bad request: {e}"))
}

pub fn log(msg: &str) {
    // systemd's journal timestamps lines, so stderr is enough.
    eprintln!("{msg}");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tailscale::Caller;
    use crate::wol::MacAddr;
    use std::net::Ipv4Addr;
    use std::sync::atomic::AtomicUsize;

    struct FakeWhoIs;
    impl Identify for FakeWhoIs {
        fn whois(&self, _: SocketAddr) -> Result<Caller, String> {
            Ok(Caller {
                login: "me@example.com".into(),
                node: "laptop".into(),
            })
        }
    }

    fn relay(sent: Arc<AtomicUsize>) -> Relay {
        let hosts = vec![ResolvedHost {
            name: "pc".into(),
            note: None,
            target: WakeTarget {
                mac: MacAddr([1, 2, 3, 4, 5, 6]),
                broadcast: Ipv4Addr::BROADCAST,
                port: 9,
                source: None,
            },
        }];
        Relay::with_sender(
            hosts,
            ["Me@Example.com".to_string()],
            Box::new(FakeWhoIs),
            Box::new(move |t| {
                sent.fetch_add(1, Ordering::SeqCst);
                Ok(SocketAddr::from((t.broadcast, t.port)))
            }),
        )
    }

    #[test]
    fn wakes_known_host_with_cooldown() {
        let sent = Arc::new(AtomicUsize::new(0));
        let r = relay(sent.clone());
        let resp = r.process(Request::Wake { host: "PC".into() });
        assert!(resp.ok, "{resp:?}");
        assert_eq!(sent.load(Ordering::SeqCst), 1);
        let resp = r.process(Request::Wake { host: "pc".into() });
        assert!(resp.ok && resp.message.contains("already"), "{resp:?}");
        assert_eq!(sent.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn unknown_host_and_list() {
        let r = relay(Arc::new(AtomicUsize::new(0)));
        assert!(!r.process(Request::Wake { host: "nas".into() }).ok);
        let list = r.process(Request::List);
        assert_eq!(list.hosts.len(), 1);
        assert_eq!(list.hosts[0].mac, "01:02:03:04:05:06");
    }

    #[test]
    fn refuses_non_tailnet_peers_over_tcp() {
        // Loopback is not a tailnet address, so the relay must refuse before reading.
        let sent = Arc::new(AtomicUsize::new(0));
        let r = Arc::new(relay(sent.clone()));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || r.serve(listener));
        let mut s = TcpStream::connect(addr).unwrap();
        s.write_all(b"{\"op\":\"wake\",\"host\":\"pc\"}\n").unwrap();
        let mut out = String::new();
        BufReader::new(s).read_line(&mut out).unwrap();
        let resp: Response = serde_json::from_str(&out).unwrap();
        assert!(!resp.ok);
        assert_eq!(sent.load(Ordering::SeqCst), 0);
    }
}
