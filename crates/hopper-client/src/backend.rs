//! Background worker: talks to Tailscale and the wake relay on a Tokio
//! runtime so the UI thread never blocks. The UI sends [`Command`]s and polls
//! [`Event`]s once per frame; the worker wakes the UI when one arrives.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use eframe::egui;
use hopper_tailscale::{Device, LocalClient, devices};
use hopper_wake::protocol::{HostInfo, Request};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

use crate::{demo, wake};

pub enum Command {
    /// Re-read the tailnet device list.
    Refresh,
    /// Ask the relay which hosts it can wake.
    ListRelayHosts { relay: String },
    /// Look for a wake relay among these addresses (your other machines).
    FindRelay { candidates: Vec<(String, String)> },
    /// Ask the relay to wake `host`; `device` is the stable ID it belongs to.
    Wake {
        device: String,
        host: String,
        relay: String,
    },
}

pub enum Event {
    Tailnet(Result<Snapshot, String>),
    RelayHosts(Result<Vec<HostInfo>, String>),
    /// (address, machine name, hosts) of the relay found, if any.
    RelayFound(Option<(String, String, Vec<HostInfo>)>),
    Woke {
        device: String,
        result: Result<String, String>,
    },
}

/// One read of the tailnet.
#[derive(Clone)]
pub struct Snapshot {
    pub devices: Vec<Device>,
    /// `Running`, `NeedsLogin`, `Stopped`, ...
    pub backend_state: String,
    pub tailnet: String,
    pub health: Vec<String>,
}

pub struct Backend {
    tx: UnboundedSender<Command>,
    rx: mpsc::Receiver<Event>,
}

impl Backend {
    pub fn spawn(ctx: egui::Context, demo_mode: bool) -> Backend {
        let (tx, mut cmd_rx) = unbounded_channel::<Command>();
        let (ev_tx, rx) = mpsc::channel::<Event>();
        let send = move |ev: Event| {
            // The UI has gone away if this fails; nothing to do.
            let _ = ev_tx.send(ev);
            ctx.request_repaint();
        };
        std::thread::Builder::new()
            .name("hopper-backend".into())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                    .expect("tokio runtime");
                rt.block_on(async move {
                    let mut ts: Option<LocalClient> = None;
                    let demo_awake = Arc::new(AtomicBool::new(false));
                    while let Some(cmd) = cmd_rx.recv().await {
                        match cmd {
                            Command::Refresh => {
                                let r = if demo_mode {
                                    Ok(snapshot(demo::status(demo_awake.load(Ordering::Relaxed))))
                                } else {
                                    refresh(&mut ts).await
                                };
                                send(Event::Tailnet(r));
                            }
                            Command::ListRelayHosts { relay } => {
                                let send = send.clone();
                                tokio::spawn(async move {
                                    let r = if demo_mode {
                                        Ok(demo::relay_hosts())
                                    } else {
                                        wake::ask(&relay, &Request::List).await.map(|r| r.hosts)
                                    };
                                    send(Event::RelayHosts(r));
                                });
                            }
                            Command::FindRelay { candidates } => {
                                let send = send.clone();
                                tokio::spawn(async move {
                                    let found = if demo_mode {
                                        Some(("100.101.0.4".into(), "mac-mini".into(), demo::relay_hosts()))
                                    } else {
                                        let addrs = candidates.iter().map(|(a, _)| a.clone()).collect();
                                        wake::find(addrs).await.map(|(addr, hosts)| {
                                            let name = candidates
                                                .iter()
                                                .find(|(a, _)| *a == addr)
                                                .map(|(_, n)| n.clone())
                                                .unwrap_or_default();
                                            (addr, name, hosts)
                                        })
                                    };
                                    send(Event::RelayFound(found));
                                });
                            }
                            Command::Wake {
                                device,
                                host,
                                relay,
                            } => {
                                let send = send.clone();
                                let demo_awake = demo_awake.clone();
                                tokio::spawn(async move {
                                    let result = if demo_mode {
                                        tokio::time::sleep(Duration::from_millis(600)).await;
                                        // Pretend the PC finishes booting a few seconds later.
                                        let awake = demo_awake.clone();
                                        tokio::spawn(async move {
                                            tokio::time::sleep(Duration::from_secs(4)).await;
                                            awake.store(true, Ordering::Relaxed);
                                        });
                                        Ok(format!("sent wake packet for {host}"))
                                    } else {
                                        wake::ask(&relay, &Request::Wake { host })
                                            .await
                                            .map(|r| r.message)
                                    };
                                    send(Event::Woke { device, result });
                                });
                            }
                        }
                    }
                });
            })
            .expect("spawn backend thread");
        Backend { tx, rx }
    }

    pub fn send(&self, cmd: Command) {
        let _ = self.tx.send(cmd);
    }

    pub fn poll(&self) -> impl Iterator<Item = Event> + '_ {
        self.rx.try_iter()
    }
}

async fn refresh(ts: &mut Option<LocalClient>) -> Result<Snapshot, String> {
    if ts.is_none() {
        *ts = Some(LocalClient::discover().map_err(|e| e.to_string())?);
    }
    let client = ts.as_ref().expect("set above");
    match client.status().await {
        Ok(status) => Ok(snapshot(status)),
        Err(e) => {
            // Tailscale may have restarted on a new port or token; find it again next time.
            *ts = None;
            Err(e.to_string())
        }
    }
}

fn snapshot(status: hopper_tailscale::Status) -> Snapshot {
    Snapshot {
        devices: devices(&status),
        backend_state: status.backend_state.clone(),
        tailnet: status
            .current_tailnet
            .as_ref()
            .map(|t| t.name.clone())
            .unwrap_or_default(),
        health: status.health.clone().unwrap_or_default(),
    }
}
