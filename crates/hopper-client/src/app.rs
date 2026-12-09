//! The Hopper client window: a dashboard of your machines and a settings page.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use eframe::egui::{
    self, Align, Color32, CornerRadius, Frame, Layout, Margin, RichText, Sense, Stroke, Ui, vec2,
};
use hopper_host::service::{HostConfig, HostHandle, HostStatus};
use hopper_stream::host::Viewer;
use hopper_tailscale::{Device, OsKind};
use hopper_wake::protocol::HostInfo;

use crate::backend::{Backend, Command, Event, Snapshot};
use crate::model::{self, Connectable, PathQuality};
use crate::settings::{Settings, StreamSize, Theme};
use crate::tray::{Tray, TrayAction, TrayState};
use crate::video::view::{Action, VideoView};
use crate::video::{Limits, VideoSession};

const GREEN: Color32 = Color32::from_rgb(0x2f, 0xa8, 0x4f);
const AMBER: Color32 = Color32::from_rgb(0xd0, 0x8a, 0x1c);
const RED: Color32 = Color32::from_rgb(0xd0, 0x45, 0x3d);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Screen {
    Machines,
    Settings,
}

enum WakeState {
    Sending,
    /// The relay sent the packet; waiting for the machine to show up online.
    Sent { at: Instant },
    Failed(String),
    /// The packet went out but the machine never came online.
    NoShow,
}

/// Looking for the wake relay among your machines, when none is set.
#[derive(Clone, PartialEq, Eq)]
enum RelaySearch {
    NotTried,
    Searching,
    /// Found on this machine (name).
    Found(String),
    NotFound,
}

/// Shown when a wake doesn't bring a machine back.
const WAKE_HELP: &str = "The relay sent the wake packet, but the machine hasn't come back on \
Tailscale. Wake-on-LAN almost always needs a wired (Ethernet) connection: most Wi-Fi adapters \
can't wake a sleeping PC, and none can wake one that's shut down. Also check that Wake-on-LAN \
is on in the BIOS and in the network adapter's settings, and that Windows Fast Startup is off \
(see the hopper-wake README).";

/// How long to keep saying "waking" before giving up on a machine coming online.
const WAKE_WAIT: Duration = Duration::from_secs(120);

pub struct HopperApp {
    demo: bool,
    settings: Settings,
    settings_path: Option<PathBuf>,
    saved_settings: Settings,
    save_error: Option<String>,
    backend: Backend,
    screen: Screen,
    tailnet: Option<Result<Snapshot, String>>,
    last_refresh: Option<Instant>,
    relay_hosts: Option<Result<Vec<HostInfo>, String>>,
    relay_asked: Option<String>,
    wakes: HashMap<String, WakeState>,
    relay_search: RelaySearch,
    video: Option<VideoSession>,
    view: VideoView,
    /// `--connect ADDR`: open a session to this address at startup.
    connect_arg: Option<std::net::SocketAddr>,
    /// The in-process host, running while `settings.host_enabled` is on.
    host: Option<HostHandle>,
    /// "Quit Hopper" was pressed: let the window close even while hosting.
    quitting: bool,
    /// Menu bar / notification area icon (macOS and Windows).
    tray: Option<Tray>,
    /// The window is hidden and only the tray icon is left.
    hidden: bool,
    /// Start at login is on (read from the OS, not from settings).
    login_enabled: bool,
    login_error: Option<String>,
    /// Another launch of Hopper asked this one to show its window.
    show_requests: Option<std::sync::mpsc::Receiver<()>>,
}

impl HopperApp {
    /// `background`: started at login, so stay hidden in the tray.
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        demo: bool,
        connect: Option<std::net::SocketAddr>,
        background: bool,
        primary: Option<crate::instance::Primary>,
    ) -> Self {
        let settings_path = if demo {
            None
        } else {
            Settings::default_path()
        };
        let mut settings = settings_path
            .as_deref()
            .map(Settings::load)
            .unwrap_or_default();
        if demo {
            settings.wake_relay = "mac-mini".into();
        }
        apply_theme(&cc.egui_ctx, settings.theme);
        cc.egui_ctx.global_style_mut(|s| {
            s.spacing.item_spacing = vec2(8.0, 6.0);
            s.spacing.button_padding = vec2(10.0, 4.0);
        });
        let backend = Backend::spawn(cc.egui_ctx.clone(), demo);
        let tray = match Tray::new(&cc.egui_ctx) {
            Ok(t) => Some(t),
            Err(e) => {
                log::info!("no tray icon: {e}");
                None
            }
        };
        if background {
            if tray.is_some() {
                crate::tray::set_dock_icon(false);
            } else {
                // Nowhere to come back from: show the window after all.
                cc.egui_ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            }
        }
        if !demo {
            crate::login::refresh();
        }
        let mut app = HopperApp {
            demo,
            saved_settings: settings.clone(),
            settings,
            settings_path,
            save_error: None,
            backend,
            screen: Screen::Machines,
            tailnet: None,
            last_refresh: None,
            relay_hosts: None,
            relay_asked: None,
            wakes: HashMap::new(),
            relay_search: RelaySearch::NotTried,
            video: None,
            view: VideoView::new(&Settings::default()),
            connect_arg: connect,
            host: None,
            quitting: false,
            hidden: background && tray.is_some(),
            tray,
            login_enabled: !demo && crate::login::is_enabled(),
            login_error: None,
            show_requests: primary.map(|p| {
                let ctx = cc.egui_ctx.clone();
                p.serve(move || ctx.request_repaint())
            }),
        };
        app.refresh();
        app.ask_relay_hosts();
        app
    }

    fn refresh(&mut self) {
        self.last_refresh = Some(Instant::now());
        self.backend.send(Command::Refresh);
    }

    fn ask_relay_hosts(&mut self) {
        let relay = self.settings.wake_relay.trim().to_string();
        self.relay_asked = Some(relay.clone());
        if relay.is_empty() {
            self.relay_hosts = None;
            return;
        }
        self.backend.send(Command::ListRelayHosts { relay });
    }

    /// Asks each of your other online machines whether it runs the wake
    /// relay. Macs first: the relay usually lives on the Mac mini.
    fn find_relay(&mut self) {
        let Some(Ok(snap)) = &self.tailnet else { return };
        let mut devices: Vec<&Device> = snap
            .devices
            .iter()
            .filter(|d| d.online && !d.is_self && d.owned_by_me)
            .collect();
        devices.sort_by_key(|d| d.os != OsKind::MacOs);
        let candidates = devices
            .iter()
            .filter_map(|d| Some((d.connect_ip()?.to_string(), d.name.clone())))
            .collect();
        self.relay_search = RelaySearch::Searching;
        self.backend.send(Command::FindRelay { candidates });
    }

    fn handle_events(&mut self) {
        let events: Vec<Event> = self.backend.poll().collect();
        for ev in events {
            match ev {
                Event::Tailnet(r) => {
                    if let Ok(snap) = &r {
                        // A machine that came online is done waking.
                        for d in snap.devices.iter().filter(|d| d.online) {
                            if matches!(self.wakes.get(&d.stable_id), Some(WakeState::Sent { .. })) {
                                self.wakes.remove(&d.stable_id);
                            }
                        }
                    }
                    let first_ok = r.is_ok();
                    self.tailnet = Some(r);
                    if first_ok
                        && self.settings.wake_relay.trim().is_empty()
                        && self.relay_search == RelaySearch::NotTried
                    {
                        self.find_relay();
                    }
                }
                Event::RelayHosts(r) => self.relay_hosts = Some(r),
                Event::RelayFound(found) => match found {
                    Some((addr, name, hosts)) => {
                        self.settings.wake_relay = addr.clone();
                        self.relay_asked = Some(addr);
                        self.relay_hosts = Some(Ok(hosts));
                        self.relay_search = RelaySearch::Found(name);
                    }
                    None => self.relay_search = RelaySearch::NotFound,
                },
                Event::Woke { device, result } => {
                    let state = match result {
                        Ok(_) => WakeState::Sent { at: Instant::now() },
                        Err(e) => WakeState::Failed(e),
                    };
                    self.wakes.insert(device, state);
                    // Poll the tailnet sooner so the card flips to online quickly.
                    self.refresh();
                }
            }
        }
        for w in self.wakes.values_mut() {
            if matches!(w, WakeState::Sent { at } if at.elapsed() >= WAKE_WAIT) {
                *w = WakeState::NoShow;
            }
        }
    }

    /// Starts or stops the in-process host to match the setting.
    fn sync_host(&mut self, ctx: &egui::Context) {
        let want = self.settings.host_enabled && !self.demo;
        if want && self.host.is_none() {
            let ctx = ctx.clone();
            self.host = Some(HostHandle::start(HostConfig::default(), move || ctx.request_repaint()));
        } else if !want && let Some(h) = self.host.take() {
            h.stop();
        }
    }

    /// While hosting, the close button hides the window to the menu bar /
    /// notification area (or minimizes it where there's no tray icon) so the
    /// machine stays reachable. Quit from the tray menu or the status bar.
    fn handle_close(&mut self, ctx: &egui::Context) {
        let keep = self.host.is_some() && self.settings.keep_hosting_when_closed && !self.quitting;
        if keep && ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            if self.tray.is_some() {
                self.hide_window(ctx);
            } else {
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
            }
        }
    }

    fn hide_window(&mut self, ctx: &egui::Context) {
        self.hidden = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        crate::tray::set_dock_icon(false);
    }

    fn show_window(&mut self, ctx: &egui::Context) {
        self.hidden = false;
        crate::tray::set_dock_icon(true);
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        // The list may be stale after a while hidden.
        self.refresh();
    }

    fn quit(&mut self, ctx: &egui::Context) {
        self.quitting = true;
        if self.hidden {
            // Some platforms ignore Close for a hidden window.
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    /// Acts on tray menu picks and keeps the icon and menu current. Runs
    /// while the window is hidden too.
    fn handle_tray(&mut self, ctx: &egui::Context) {
        let Some(tray) = &self.tray else { return };
        for action in tray.poll() {
            match action {
                TrayAction::ShowWindow => self.show_window(ctx),
                TrayAction::ToggleHosting => self.settings.host_enabled = !self.settings.host_enabled,
                TrayAction::Disconnect => {
                    if let Some(h) = &self.host {
                        h.viewers().disconnect();
                    }
                }
                TrayAction::Quit => self.quit(ctx),
            }
        }
        let state = self.tray_state();
        if let Some(tray) = &mut self.tray {
            tray.show(&state);
        }
    }

    fn tray_state(&self) -> TrayState {
        TrayState {
            hosting: self.settings.host_enabled,
            status: match self.host_summary() {
                Some((_, text, _)) => text,
                None => "Not hosting".into(),
            },
            viewer: self.viewer().map(|v| v.client_name),
        }
    }

    /// Who is controlling this machine right now.
    fn viewer(&self) -> Option<Viewer> {
        self.host.as_ref()?.viewers().current()
    }

    /// "MacBook-Air connected for 5 min" and a Disconnect button.
    fn viewer_line(&self, ui: &mut Ui) {
        let Some(v) = self.viewer() else { return };
        let mins = v.since.elapsed().map(|d| d.as_secs() / 60).unwrap_or_default();
        let since = match mins {
            0 => "just now".to_string(),
            1..60 => format!("for {mins} min"),
            _ => format!("for {} h {} min", mins / 60, mins % 60),
        };
        dot(ui, GREEN);
        ui.label(RichText::new(format!("{} connected {since}", v.client_name)).strong())
            .on_hover_text(format!("{} is controlling this machine.", v.who));
        if ui
            .small_button("Disconnect")
            .on_hover_text("End their session. They can connect again.")
            .clicked()
            && let Some(h) = &self.host
        {
            h.viewers().disconnect();
        }
        ui.ctx().request_repaint_after(Duration::from_secs(30));
    }

    /// (dot colour, one-line status, longer hint) for the host.
    fn host_summary(&self) -> Option<(Color32, String, Option<String>)> {
        if self.demo && self.settings.host_enabled {
            return Some((AMBER, "Hosting is off in demo mode".into(), None));
        }
        let status = self.host.as_ref()?.status();
        Some(match status {
            HostStatus::Starting => (AMBER, "Starting host…".into(), None),
            HostStatus::Listening { addr, name } => (
                GREEN,
                format!("Hosting as {name}"),
                Some(format!(
                    "Your other machines can connect to this one (listening on {addr}). \
                     Only devices signed in to your Tailscale account are let in."
                )),
            ),
            HostStatus::NeedsPermission => (
                RED,
                "Host needs Screen Recording permission".into(),
                Some(
                    "Allow Hopper in System Settings › Privacy & Security › Screen Recording, \
                     then quit and reopen Hopper."
                        .into(),
                ),
            ),
            HostStatus::Failed(e) => (
                RED,
                "Host not running".into(),
                Some(format!("{e}\nRetrying every 10 seconds.")),
            ),
            HostStatus::Stopped => (Color32::GRAY, "Host stopped".into(), None),
        })
    }

    fn persist_settings(&mut self) {
        if self.settings == self.saved_settings {
            return;
        }
        if let Some(path) = &self.settings_path {
            self.save_error = self
                .settings
                .save(path)
                .err()
                .map(|e| format!("Couldn't save settings to {}: {e}", path.display()));
        }
        self.saved_settings = self.settings.clone();
    }

    fn relay_host_list(&self) -> &[HostInfo] {
        match &self.relay_hosts {
            Some(Ok(h)) => h,
            _ => &[],
        }
    }

    // ---- top and bottom bars -------------------------------------------------

    fn top_bar(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.add_space(4.0);
            ui.label(RichText::new("Hopper").heading().strong());
            ui.add_space(16.0);
            ui.selectable_value(&mut self.screen, Screen::Machines, "Machines");
            ui.selectable_value(&mut self.screen, Screen::Settings, "Settings");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .button("⟳ Refresh")
                    .on_hover_text("Re-read the device list from Tailscale")
                    .clicked()
                {
                    self.refresh();
                    self.ask_relay_hosts();
                }
                if self.demo {
                    ui.label(RichText::new("DEMO DATA").small().color(AMBER));
                }
            });
        });
    }

    fn status_bar(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            match &self.tailnet {
                None => {
                    ui.spinner();
                    ui.label("Looking for Tailscale…");
                }
                Some(Err(_)) => {
                    dot(ui, RED);
                    ui.label("Tailscale not reachable");
                }
                Some(Ok(s)) => {
                    let ok = s.backend_state == "Running";
                    dot(ui, if ok { GREEN } else { AMBER });
                    let mut text = format!("Tailscale {}", s.backend_state.to_lowercase());
                    if !s.tailnet.is_empty() {
                        text += &format!(" · {}", s.tailnet);
                    }
                    if let Some(me) = s.devices.iter().find(|d| d.is_self) {
                        text += &format!(" · this is {}", me.name);
                    }
                    ui.label(text);
                }
            }
            if let Some((color, text, hint)) = self.host_summary() {
                ui.separator();
                dot(ui, color);
                let resp = ui.label(text);
                if let Some(h) = hint {
                    resp.on_hover_text(h);
                }
                if self.viewer().is_some() {
                    ui.separator();
                    self.viewer_line(ui);
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(
                    RichText::new(format!("v{}", env!("CARGO_PKG_VERSION")))
                        .small()
                        .weak(),
                );
                if self.host.is_some()
                    && self.settings.keep_hosting_when_closed
                    && ui
                        .small_button("Quit Hopper")
                        .on_hover_text("Stop hosting and quit. Closing the window only minimizes it while hosting.")
                        .clicked()
                {
                    self.quit(ui.ctx());
                }
            });
        });
    }

    // ---- machines ------------------------------------------------------------

    fn machines(&mut self, ui: &mut Ui) {
        let snap = match &self.tailnet {
            None => {
                ui.add_space(40.0);
                ui.vertical_centered(|ui| {
                    ui.spinner();
                    ui.label("Reading your tailnet…");
                });
                return;
            }
            Some(Err(e)) => {
                banner(
                    ui,
                    RED,
                    "Can't reach Tailscale",
                    &format!(
                        "{e}\n\nHopper finds your machines through Tailscale. Make sure the \
                         Tailscale app is installed, running and signed in, then press Refresh."
                    ),
                );
                return;
            }
            Some(Ok(s)) => s.clone(),
        };

        if snap.backend_state != "Running" {
            let hint = match snap.backend_state.as_str() {
                "NeedsLogin" => "Sign in to Tailscale to see your machines.",
                "Stopped" => "Tailscale is turned off. Turn it on in the Tailscale app.",
                "NeedsMachineAuth" => "This machine is waiting for approval in the Tailscale admin console.",
                _ => "Tailscale is starting up.",
            };
            banner(ui, AMBER, &format!("Tailscale is {}", snap.backend_state), hint);
        }
        for h in &snap.health {
            banner(ui, AMBER, "Tailscale warning", h);
        }
        if let Some(Err(e)) = &self.relay_hosts {
            banner(
                ui,
                AMBER,
                "Wake relay not reachable",
                &format!("{e}\nWake buttons are off until it answers. Check it in Settings."),
            );
        }

        let list = model::visible_devices(&snap.devices, self.settings.show_all_devices);
        if list.is_empty() {
            ui.add_space(40.0);
            ui.vertical_centered(|ui| {
                ui.label(RichText::new("No machines to connect to yet").heading());
                ui.label(
                    "Install Hopper and Tailscale on your Windows PC or Mac, sign in to the \
                     same Tailscale account, and they show up here.",
                );
                ui.checkbox(&mut self.settings.show_all_devices, "Show every tailnet device");
            });
            return;
        }

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or_default();
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for d in &list {
                    self.device_card(ui, d, now);
                    ui.add_space(8.0);
                }
            });
    }

    fn device_card(&mut self, ui: &mut Ui, d: &Device, now: i64) {
        let wake_name = model::wake_name(d, self.relay_host_list(), &self.settings.wake_names);
        let visuals = ui.visuals().clone();
        Frame::new()
            .fill(visuals.faint_bg_color)
            .stroke(Stroke::new(1.0, visuals.widgets.noninteractive.bg_stroke.color))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::symmetric(14, 12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(RichText::new(os_glyph(d.os)).size(26.0));
                    ui.add_space(6.0);
                    ui.vertical(|ui| {
                        ui.horizontal(|ui| {
                            dot(ui, if d.online { GREEN } else { Color32::GRAY });
                            ui.label(RichText::new(&d.name).size(17.0).strong());
                            if d.is_self {
                                pill(ui, "this machine", visuals.weak_text_color());
                            }
                            if !d.owned_by_me {
                                pill(ui, "not yours", AMBER);
                            }
                        });
                        let ip = d.connect_ip().map(|ip| ip.to_string()).unwrap_or_default();
                        ui.label(
                            RichText::new(format!("{} · {ip}", model::os_label(d.os)))
                                .color(visuals.weak_text_color()),
                        );
                        ui.horizontal(|ui| {
                            if d.online {
                                let (q, label, tip) = model::path_label(&d.path);
                                let color = match q {
                                    PathQuality::Direct => GREEN,
                                    PathQuality::Relayed => AMBER,
                                    PathQuality::Unknown => visuals.weak_text_color(),
                                };
                                pill(ui, &label, color).on_hover_text(tip);
                            } else {
                                let seen = d
                                    .last_seen
                                    .as_deref()
                                    .map(|t| format!("Offline · last seen {}", model::ago(t, now)))
                                    .unwrap_or_else(|| "Offline".into());
                                ui.label(RichText::new(seen).color(visuals.weak_text_color()));
                            }
                            self.wake_status(ui, d);
                        });
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let connect = model::connectable(d);
                        let btn = egui::Button::new(RichText::new("Connect").strong())
                            .min_size(vec2(96.0, 30.0));
                        let resp = ui.add_enabled(connect == Connectable::Yes, btn);
                        let resp = match connect {
                            Connectable::No(why) => resp.on_disabled_hover_text(why),
                            Connectable::Yes => resp.on_hover_text(format!("Open {}", d.dns_name)),
                        };
                        if resp.clicked() {
                            self.start_session(ui.ctx(), d);
                        }
                        if let Some(wake) = self.wake_button(d, wake_name) {
                            let busy = matches!(
                                self.wakes.get(&d.stable_id),
                                Some(WakeState::Sending | WakeState::Sent { .. })
                            );
                            let btn = egui::Button::new("⏻ Wake").min_size(vec2(80.0, 30.0));
                            let resp = ui.add_enabled(wake.host.is_some() && !busy, btn);
                            let resp = if wake.host.is_some() {
                                resp.on_hover_text(&wake.tip).on_disabled_hover_text("Waking…")
                            } else {
                                resp.on_disabled_hover_text(&wake.tip)
                            };
                            if resp.clicked()
                                && let Some(host) = wake.host
                            {
                                self.wakes.insert(d.stable_id.clone(), WakeState::Sending);
                                self.backend.send(Command::Wake {
                                    device: d.stable_id.clone(),
                                    host,
                                    relay: self.settings.wake_relay.clone(),
                                });
                            }
                        }
                    });
                });
            });
    }

    /// The Wake button for an offline machine of yours: enabled with the
    /// relay entry to wake, or disabled with the reason.
    fn wake_button(&self, d: &Device, wake_name: Option<String>) -> Option<WakeButton> {
        if d.is_self || d.online || !d.owned_by_me || !d.os.can_host() {
            return None;
        }
        let relay = self.settings.wake_relay.trim();
        let off = |tip: String| Some(WakeButton { host: None, tip });
        if relay.is_empty() {
            return off(match self.relay_search {
                RelaySearch::Searching => "Looking for the wake relay on your tailnet…".into(),
                _ => "No wake relay found. Set one up in Settings › Wake relay.".into(),
            });
        }
        match &self.relay_hosts {
            None => off("Asking the wake relay…".into()),
            Some(Err(e)) => off(format!("The wake relay at {relay} isn't answering: {e}")),
            Some(Ok(hosts)) => match wake_name {
                None => off(format!(
                    "The wake relay at {relay} has no entry for {}. Add its MAC address to \
                     wake-relay.toml on the relay, or pick an entry in Settings › Wake relay.",
                    d.name
                )),
                Some(host) => {
                    let note = hosts
                        .iter()
                        .find(|h| h.name == host)
                        .and_then(|h| h.note.clone())
                        .map(|n| format!(" ({n})"))
                        .unwrap_or_default();
                    Some(WakeButton {
                        tip: format!(
                            "Ask the wake relay at {relay} to send a Wake-on-LAN packet to \"{host}\"{note}"
                        ),
                        host: Some(host),
                    })
                }
            },
        }
    }

    fn wake_status(&self, ui: &mut Ui, d: &Device) {
        match self.wakes.get(&d.stable_id) {
            Some(WakeState::Sending) => {
                ui.spinner();
                ui.label("Sending wake…");
            }
            Some(WakeState::Sent { at }) if !d.online => {
                ui.spinner();
                ui.label(format!("Waking… {}s", at.elapsed().as_secs())).on_hover_text(
                    "The wake packet went out. A PC usually rejoins Tailscale 10 to 40 seconds \
                     after waking from sleep, longer from shutdown.",
                );
                ui.ctx().request_repaint_after(Duration::from_secs(1));
            }
            Some(WakeState::Failed(e)) => {
                ui.label(RichText::new("Wake failed").color(RED)).on_hover_text(e);
            }
            Some(WakeState::NoShow) if !d.online => {
                ui.label(RichText::new("Didn't wake up").color(AMBER))
                    .on_hover_text(WAKE_HELP);
            }
            _ => {}
        }
    }

    fn client_name(&self) -> String {
        self.tailnet
            .as_ref()
            .and_then(|t| t.as_ref().ok())
            .and_then(|t| t.devices.iter().find(|d| d.is_self).map(|d| d.name.clone()))
            .or_else(|| std::env::var("COMPUTERNAME").ok())
            .or_else(|| std::env::var("HOSTNAME").ok())
            .unwrap_or_else(|| "hopper-client".into())
    }

    fn limits(&self) -> Limits {
        let (max_width, max_height) = self.settings.stream_size.limits();
        Limits {
            max_width,
            max_height,
            max_fps: self.settings.max_fps,
            audio: self.settings.audio,
        }
    }

    fn start_session(&mut self, ctx: &egui::Context, d: &Device) {
        let Some(ip) = d.connect_ip() else { return };
        let addr = std::net::SocketAddr::new(ip, hopper_proto::DEFAULT_PORT);
        self.open(ctx, d.stable_id.clone(), d.name.clone(), Some(d.os), addr);
    }

    fn open(
        &mut self,
        ctx: &egui::Context,
        id: String,
        name: String,
        os: Option<OsKind>,
        addr: std::net::SocketAddr,
    ) {
        self.view = VideoView::new(&self.settings);
        self.video = Some(VideoSession::start(
            ctx.clone(),
            id,
            name,
            os,
            addr,
            self.client_name(),
            self.limits(),
        ));
    }

    /// Tailscale's current path to the session's host, for the overlay.
    fn session_path(&self, id: &str) -> Option<(PathQuality, String)> {
        let snap = self.tailnet.as_ref()?.as_ref().ok()?;
        let d = snap.devices.iter().find(|d| d.stable_id == id)?;
        let (q, label, tip) = model::path_label(&d.path);
        Some((q, format!("{label}: {tip}")))
    }

    // ---- settings ------------------------------------------------------------

    fn settings_page(&mut self, ui: &mut Ui) {
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.set_max_width(640.0);

            self.host_settings(ui);

            section(ui, "Wake relay");
            ui.label(
                RichText::new(
                    "The always-on machine that sends Wake-on-LAN packets for you (the Mac mini). \
                     Use its Tailscale name or IP; the port defaults to 9009, or press Find.",
                )
                .color(ui.visuals().weak_text_color()),
            );
            ui.horizontal(|ui| {
                let edit = ui.add(
                    egui::TextEdit::singleline(&mut self.settings.wake_relay)
                        .hint_text("mac-mini")
                        .desired_width(260.0),
                );
                let check = ui.button("Check").clicked();
                let searching = self.relay_search == RelaySearch::Searching;
                if ui
                    .add_enabled(!searching, egui::Button::new("Find"))
                    .on_hover_text("Ask each of your other machines whether it runs the wake relay")
                    .clicked()
                {
                    self.find_relay();
                }
                if check || (edit.lost_focus() && self.relay_asked.as_deref() != Some(self.settings.wake_relay.trim())) {
                    self.relay_hosts = None;
                    self.ask_relay_hosts();
                }
            });
            match &self.relay_search {
                RelaySearch::Searching => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Looking for the relay on your machines…");
                    });
                }
                RelaySearch::Found(name) => {
                    ui.label(format!("Found the relay on {name}."));
                }
                RelaySearch::NotFound => {
                    ui.colored_label(
                        AMBER,
                        "None of your online machines answered as a wake relay. Set one up with \
                         the hopper-wake README, then press Find.",
                    );
                }
                RelaySearch::NotTried => {}
            }
            match (&self.relay_hosts, self.settings.wake_relay.trim().is_empty()) {
                (_, true) => {
                    ui.label("No relay set: Wake buttons are off.");
                }
                (None, false) => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Asking the relay…");
                    });
                }
                (Some(Ok(hosts)), false) => {
                    ui.horizontal(|ui| {
                        dot(ui, GREEN);
                        ui.label(format!("Relay answered. It can wake {} machine(s).", hosts.len()));
                    });
                }
                (Some(Err(e)), false) => {
                    ui.horizontal(|ui| {
                        dot(ui, RED);
                        ui.label(e);
                    });
                }
            }

            self.wake_mapping(ui);
            ui.label(
                RichText::new(
                    "Wake-on-LAN needs the sleeping machine on a wired (Ethernet) connection in \
                     almost every case. A PC on Wi-Fi usually can't be woken this way.",
                )
                .color(ui.visuals().weak_text_color()),
            );

            section(ui, "Streaming");
            ui.horizontal(|ui| {
                ui.label("Largest stream");
                for size in [StreamSize::P1080, StreamSize::P1440, StreamSize::Native] {
                    ui.selectable_value(&mut self.settings.stream_size, size, size.label());
                }
            });
            ui.label(
                RichText::new(
                    "Hosts with bigger screens scale down to this. 1080p keeps 60 fps easy; \
                     Native is sharpest on a fast LAN.",
                )
                .color(ui.visuals().weak_text_color()),
            );
            ui.horizontal(|ui| {
                ui.label("Frame rate");
                ui.selectable_value(&mut self.settings.max_fps, 30, "30");
                ui.selectable_value(&mut self.settings.max_fps, 60, "60");
                ui.selectable_value(&mut self.settings.max_fps, 120, "120");
            });
            ui.checkbox(&mut self.settings.audio, "Play the host's sound");
            ui.checkbox(
                &mut self.settings.show_stats,
                "Show the stats overlay when a session starts (Ctrl+Alt+Shift+S toggles it)",
            );

            section(ui, "Keyboard and mouse");
            ui.checkbox(
                &mut self.settings.swap_cmd_ctrl,
                "Swap ⌘ Command and Ctrl between a Mac and a PC",
            );
            ui.label(
                RichText::new(
                    "On: ⌘C on a Mac is Ctrl+C on a Windows host, and Ctrl+C on a PC is ⌘C on a Mac host. \
                     Keys are sent by position, so the host's keyboard layout decides the characters.",
                )
                .color(ui.visuals().weak_text_color()),
            );
            ui.checkbox(
                &mut self.settings.share_clipboard,
                "Share the clipboard (text) with the machine you're controlling",
            );

            section(ui, "Machines list");
            ui.checkbox(
                &mut self.settings.show_all_devices,
                "Show every tailnet device (phones, this machine, shared and tagged nodes)",
            );
            ui.horizontal(|ui| {
                ui.label("Refresh every");
                ui.add(egui::Slider::new(&mut self.settings.refresh_secs, 2..=60).suffix(" s"));
            });

            section(ui, "Appearance");
            ui.horizontal(|ui| {
                let before = self.settings.theme;
                ui.selectable_value(&mut self.settings.theme, Theme::System, "System");
                ui.selectable_value(&mut self.settings.theme, Theme::Light, "Light");
                ui.selectable_value(&mut self.settings.theme, Theme::Dark, "Dark");
                if self.settings.theme != before {
                    apply_theme(ui.ctx(), self.settings.theme);
                }
            });

            ui.add_space(16.0);
            if let Some(e) = &self.save_error {
                ui.colored_label(RED, e);
            } else if let Some(p) = &self.settings_path {
                ui.label(
                    RichText::new(format!("Saved automatically to {}", p.display()))
                        .small()
                        .weak(),
                );
            } else {
                ui.label(RichText::new("Demo mode: settings aren't saved.").small().weak());
            }
        });
    }

    fn host_settings(&mut self, ui: &mut Ui) {
        section(ui, "This machine");
        let weak = ui.visuals().weak_text_color();
        ui.checkbox(&mut self.settings.host_enabled, "Let my other machines control this one");
        if !hopper_host::service::SCREEN_SUPPORTED {
            ui.label(RichText::new("Hosting needs Windows or macOS; this OS can only connect out.").color(AMBER));
        }
        ui.label(
            RichText::new(
                "Hopper serves this screen while it's running. Only devices signed in to your \
                 Tailscale account can connect. On a Mac, the first time asks for Screen Recording \
                 permission.",
            )
            .color(weak),
        );
        if let Some((color, text, hint)) = self.host_summary() {
            ui.horizontal(|ui| {
                dot(ui, color);
                ui.label(text);
            });
            if let Some(h) = hint {
                ui.label(RichText::new(h).color(weak));
            }
        }
        if self.viewer().is_some() {
            ui.horizontal(|ui| self.viewer_line(ui));
        }
        let where_to = if self.tray.is_some() {
            if cfg!(target_os = "macos") {
                "it hides to the menu bar"
            } else {
                "it hides to the notification area"
            }
        } else {
            "it minimizes instead"
        };
        ui.add_enabled(
            self.settings.host_enabled,
            egui::Checkbox::new(
                &mut self.settings.keep_hosting_when_closed,
                format!("Keep hosting when the window is closed ({where_to})"),
            ),
        );
        if crate::login::SUPPORTED && !self.demo {
            let mut on = self.login_enabled;
            let label = if self.tray.is_some() {
                "Start Hopper when I log in (hidden, in the menu bar or notification area)"
            } else {
                "Start Hopper when I log in"
            };
            if ui.checkbox(&mut on, label).changed() {
                self.login_error = crate::login::set(on).err();
                self.login_enabled = crate::login::is_enabled();
            }
            if self.settings.host_enabled && !self.login_enabled {
                ui.label(
                    RichText::new(
                        "Without this, the machine can only be reached after you open Hopper on it \
                         (for example after a restart or a wake).",
                    )
                    .color(weak),
                );
            }
            if let Some(e) = &self.login_error {
                ui.colored_label(RED, e);
            }
        }
    }

    fn wake_mapping(&mut self, ui: &mut Ui) {
        let Some(Ok(hosts)) = &self.relay_hosts else { return };
        let Some(Ok(snap)) = &self.tailnet else { return };
        let hosts = hosts.clone();
        let devices: Vec<Device> = snap
            .devices
            .iter()
            .filter(|d| !d.is_self && d.owned_by_me && d.os.can_host())
            .cloned()
            .collect();
        if devices.is_empty() {
            return;
        }
        ui.add_space(6.0);
        ui.label("Which relay entry wakes each machine:");
        egui::Grid::new("wake-map").num_columns(2).spacing(vec2(16.0, 6.0)).show(ui, |ui| {
            for d in &devices {
                ui.label(&d.name);
                let auto = model::wake_name(d, &hosts, &Default::default());
                let auto_text = match &auto {
                    Some(n) => format!("Automatic ({n})"),
                    None => "Not set".to_string(),
                };
                let current = self.settings.wake_names.get(&d.stable_id).cloned();
                egui::ComboBox::from_id_salt(("wake", &d.stable_id))
                    .width(220.0)
                    .selected_text(current.clone().unwrap_or_else(|| auto_text.clone()))
                    .show_ui(ui, |ui| {
                        let mut choice = current.clone();
                        ui.selectable_value(&mut choice, None, auto_text);
                        for h in &hosts {
                            let text = match &h.note {
                                Some(n) => format!("{} ({n})", h.name),
                                None => h.name.clone(),
                            };
                            ui.selectable_value(&mut choice, Some(h.name.clone()), text);
                        }
                        if choice != current {
                            match choice {
                                Some(n) => self.settings.wake_names.insert(d.stable_id.clone(), n),
                                None => self.settings.wake_names.remove(&d.stable_id),
                            };
                        }
                    });
                ui.end_row();
            }
        });
    }
}

impl eframe::App for HopperApp {
    /// Runs before every frame, and also while the window is hidden.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.handle_events();
        if self.show_requests.as_ref().is_some_and(|rx| rx.try_iter().count() > 0) {
            self.show_window(ctx);
        }
        self.handle_tray(ctx);
        self.sync_host(ctx);
        if self.hidden {
            self.persist_settings();
        }
    }

    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        self.handle_close(ui.ctx());

        if let Some(addr) = self.connect_arg.take() {
            self.open(ui.ctx(), String::new(), addr.to_string(), None, addr);
        }
        if self.video.is_some()
            && self.last_refresh.is_none_or(|t| t.elapsed() >= self.settings.refresh_interval())
        {
            // Keep the device list fresh: the overlay shows the current path.
            self.refresh();
        }
        if let Some(video) = &self.video {
            let path = self.session_path(&video.device_id);
            let action = egui::CentralPanel::no_frame()
                .show(ui, |ui| self.view.show(ui, frame, video, path))
                .inner;
            if matches!(action, Action::Disconnect) {
                self.view.release(frame.wgpu_render_state());
                self.video = None;
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
            }
            self.persist_settings();
            return;
        }

        let interval = self.settings.refresh_interval();
        if self.last_refresh.is_none_or(|t| t.elapsed() >= interval) {
            self.refresh();
        }
        ui.ctx().request_repaint_after(interval);

        egui::Panel::top("top")
            .frame(Frame::side_top_panel(ui.style()).inner_margin(Margin::symmetric(8, 8)))
            .show(ui, |ui| self.top_bar(ui));
        egui::Panel::bottom("status")
            .frame(Frame::side_top_panel(ui.style()).inner_margin(Margin::symmetric(10, 5)))
            .show(ui, |ui| self.status_bar(ui));
        egui::CentralPanel::default_margins()
            .frame(Frame::central_panel(ui.style()).inner_margin(Margin::same(14)))
            .show(ui, |ui| match self.screen {
                Screen::Machines => self.machines(ui),
                Screen::Settings => self.settings_page(ui),
            });
        self.persist_settings();
    }
}

struct WakeButton {
    /// Relay entry to wake; `None` = disabled.
    host: Option<String>,
    tip: String,
}

fn apply_theme(ctx: &egui::Context, theme: Theme) {
    ctx.set_theme(match theme {
        Theme::System => egui::ThemePreference::System,
        Theme::Light => egui::ThemePreference::Light,
        Theme::Dark => egui::ThemePreference::Dark,
    });
}

fn os_glyph(os: OsKind) -> &'static str {
    match os {
        OsKind::Windows | OsKind::Linux | OsKind::Other => "🖥",
        OsKind::MacOs => "💻",
        OsKind::Ios | OsKind::Android => "📱",
    }
}

fn dot(ui: &mut Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
    ui.painter().circle_filled(rect.center(), 4.5, color);
}

fn pill(ui: &mut Ui, text: &str, color: Color32) -> egui::Response {
    Frame::new()
        .stroke(Stroke::new(1.0, color))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(7, 1))
        .show(ui, |ui| ui.label(RichText::new(text).small().color(color)))
        .response
}

fn banner(ui: &mut Ui, color: Color32, title: &str, body: &str) {
    Frame::new()
        .stroke(Stroke::new(1.0, color))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(title).strong().color(color));
            ui.label(body);
        });
    ui.add_space(8.0);
}

fn section(ui: &mut Ui, title: &str) {
    ui.add_space(14.0);
    ui.label(RichText::new(title).size(16.0).strong());
    ui.separator();
}
