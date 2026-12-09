//! Drawing the stream: upload the newest picture into a wgpu texture that
//! egui draws, letterboxed in the window, plus the stats overlay.
//!
//! Frame pacing: the UI takes one picture per frame interval from the
//! session's playout queue (see `video/mod.rs`) and draws it straight away;
//! the window presents without waiting for vsync (see `main.rs`). The
//! overlay shows the gaps between frames arriving and being shown, and how
//! many were dropped because the queue was full.

use std::time::Instant;

use eframe::egui::{
    self, Color32, CornerRadius, Frame, Margin, Rect, RichText, Stroke, Ui, pos2, vec2,
};
use eframe::egui_wgpu::{RenderState, wgpu};

use super::{Decoded, PixelFormat, State, VideoSession, Window, now_us};
use crate::model::PathQuality;

struct Texture {
    texture: wgpu::Texture,
    id: egui::TextureId,
    size: (u32, u32),
    format: PixelFormat,
}

/// What the person asked for from the session toolbar.
pub enum Action {
    None,
    Disconnect,
}

#[derive(Default)]
pub struct VideoView {
    texture: Option<Texture>,
    pub show_stats: bool,
    shown: Window,
    latency_ms: Window,
    network_ms: Window,
    decode_ms: Window,
    upload_ms: Window,
    /// Time between consecutive shown frames.
    gap_ms: Window,
    /// Decoded frames replaced before they were shown.
    replaced: Window,
    replaced_seen: u64,
    last_shown: Option<Instant>,
    /// UI passes (one per call to `show`) and the CPU time eframe reports
    /// for each, to tell a slow UI from one that isn't woken often enough.
    passes: Window,
    pass_cpu_ms: Window,
    /// The window was resized to the stream once.
    sized: bool,
}

impl VideoView {
    pub fn new(show_stats: bool) -> Self {
        Self {
            show_stats,
            ..Default::default()
        }
    }

    fn upload(&mut self, rs: &RenderState, d: &Decoded) {
        let p = &d.picture;
        let fresh = self
            .texture
            .as_ref()
            .is_none_or(|t| t.size != (p.width, p.height) || t.format != p.format);
        if fresh {
            if let Some(old) = self.texture.take() {
                rs.renderer.write().free_texture(&old.id);
            }
            // sRGB formats, like egui's own textures, so colours match.
            let format = match p.format {
                PixelFormat::Bgra => wgpu::TextureFormat::Bgra8UnormSrgb,
                PixelFormat::Rgba => wgpu::TextureFormat::Rgba8UnormSrgb,
            };
            let texture = rs.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("hopper-video"),
                size: wgpu::Extent3d {
                    width: p.width,
                    height: p.height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            let id = rs.renderer.write().register_native_texture(
                &rs.device,
                &view,
                wgpu::FilterMode::Linear,
            );
            self.texture = Some(Texture {
                texture,
                id,
                size: (p.width, p.height),
                format: p.format,
            });
        }
        let t = self.texture.as_ref().expect("created above");
        rs.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &t.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &p.data,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(p.stride as u32),
                rows_per_image: Some(p.height),
            },
            wgpu::Extent3d {
                width: p.width,
                height: p.height,
                depth_or_array_layers: 1,
            },
        );
    }

    /// Frees the GPU texture; call when the session ends.
    pub fn release(&mut self, rs: Option<&RenderState>) {
        if let (Some(t), Some(rs)) = (self.texture.take(), rs) {
            rs.renderer.write().free_texture(&t.id);
        }
    }

    /// Draws the whole window for a session. `path` is Tailscale's current
    /// path to the host (label, tooltip, quality).
    pub fn show(
        &mut self,
        ui: &mut Ui,
        frame: &eframe::Frame,
        vs: &VideoSession,
        path: Option<(PathQuality, String)>,
    ) -> Action {
        let now = Instant::now();
        self.passes.push(now, 1.0);
        if let Some(cpu) = frame.info().cpu_usage {
            self.pass_cpu_ms.push(now, cpu as f64 * 1000.0);
        }
        let replaced = vs.decode_stats().replaced;
        if replaced > self.replaced_seen {
            self.replaced
                .push(now, (replaced - self.replaced_seen) as f64);
            self.replaced_seen = replaced;
        }
        let (next, wait) = vs.next_picture(now, self.last_shown);
        if let Some(wait) = wait {
            ui.ctx().request_repaint_after(wait);
        }
        if let Some(d) = next {
            if let Some(rs) = frame.wgpu_render_state() {
                let started = Instant::now();
                self.upload(rs, &d);
                self.upload_ms
                    .push(now, started.elapsed().as_secs_f64() * 1000.0);
            }
            self.shown.push(now, 1.0);
            if let Some(prev) = self.last_shown {
                self.gap_ms
                    .push(now, now.duration_since(prev).as_secs_f64() * 1000.0);
            }
            self.last_shown = Some(now);
            let now_local = now_us();
            if let Some(cap) = d.captured_local_us {
                self.latency_ms
                    .push(now, now_local.saturating_sub(cap) as f64 / 1000.0);
                let recv_us = hopper_stream::clock::instant_us(d.received_at);
                self.network_ms
                    .push(now, recv_us.saturating_sub(cap) as f64 / 1000.0);
            }
            self.decode_ms
                .push(now, d.decode_time.as_secs_f64() * 1000.0);
        }
        if ui.input(|i| i.key_pressed(egui::Key::F1)) {
            self.show_stats = !self.show_stats;
        }
        if ui.input(|i| i.key_pressed(egui::Key::F11)) {
            let full = ui.ctx().input(|i| i.viewport().fullscreen.unwrap_or(false));
            ui.ctx()
                .send_viewport_cmd(egui::ViewportCommand::Fullscreen(!full));
        }

        let full = ui.max_rect();
        ui.painter()
            .rect_filled(full, CornerRadius::ZERO, Color32::BLACK);
        let mut action = Action::None;

        let state = vs.state();
        match &*state {
            State::Connecting => {
                centered(ui, full, |ui| {
                    ui.spinner();
                    ui.label(
                        RichText::new(format!("Connecting to {}…", vs.device_name))
                            .color(Color32::WHITE),
                    );
                    if ui.button("Cancel").clicked() {
                        action = Action::Disconnect;
                    }
                });
            }
            State::Ended(reason) => {
                centered(ui, full, |ui| {
                    ui.label(
                        RichText::new(format!("Session with {} ended", vs.device_name))
                            .size(18.0)
                            .color(Color32::WHITE),
                    );
                    ui.label(RichText::new(reason).color(Color32::LIGHT_GRAY));
                    ui.add_space(6.0);
                    if ui.button("Back to machines").clicked() {
                        action = Action::Disconnect;
                    }
                });
            }
            State::Streaming(welcome) => {
                if !self.sized {
                    self.sized = true;
                    fit_window(ui.ctx(), welcome.width, welcome.height);
                }
                if let Some(t) = &self.texture {
                    let (w, h) = (t.size.0 as f32, t.size.1 as f32);
                    let scale = (full.width() / w).min(full.height() / h);
                    let rect = Rect::from_center_size(full.center(), vec2(w * scale, h * scale));
                    ui.painter().image(
                        t.id,
                        rect,
                        Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                        Color32::WHITE,
                    );
                } else {
                    centered(ui, full, |ui| {
                        ui.spinner();
                        ui.label(
                            RichText::new("Waiting for the first frame…").color(Color32::WHITE),
                        );
                    });
                }
                if self.show_stats {
                    self.overlay(ui, full, vs, welcome, path, now);
                }
                // Check for the next picture at least twice per frame
                // interval. The decoder thread also asks for a repaint when a
                // picture lands, but eframe ignores a cross-thread request it
                // considers already served by a later pass, and a missed one
                // costs a whole frame.
                let fps = welcome.fps.max(1) as f64;
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_secs_f64(0.5 / fps));
            }
        }
        drop(state);

        // Toolbar, top right.
        let bar = egui::Area::new(egui::Id::unique("session-toolbar"))
            .anchor(egui::Align2::RIGHT_TOP, vec2(-10.0, 10.0))
            .show(ui.ctx(), |ui| {
                Frame::new()
                    .fill(Color32::from_black_alpha(170))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::symmetric(8, 4))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let stats = ui
                                .selectable_label(
                                    self.show_stats,
                                    RichText::new("Stats").color(Color32::WHITE),
                                )
                                .on_hover_text("F1");
                            if stats.clicked() {
                                self.show_stats = !self.show_stats;
                            }
                            if ui.button("⛶").on_hover_text("Full screen (F11)").clicked() {
                                let full =
                                    ui.ctx().input(|i| i.viewport().fullscreen.unwrap_or(false));
                                ui.ctx()
                                    .send_viewport_cmd(egui::ViewportCommand::Fullscreen(!full));
                            }
                            if ui.button("Disconnect").clicked() {
                                action = Action::Disconnect;
                            }
                        })
                    })
            });
        let _ = bar;
        action
    }

    fn overlay(
        &self,
        ui: &mut Ui,
        full: Rect,
        vs: &VideoSession,
        welcome: &hopper_proto::Welcome,
        path: Option<(PathQuality, String)>,
        now: Instant,
    ) {
        let net = vs.net_stats().unwrap_or_default();
        let dec = vs.decode_stats();
        let ms = |w: &Window| {
            w.mean()
                .map(|v| format!("{v:.1} ms"))
                .unwrap_or_else(|| "…".into())
        };
        let mut rows: Vec<(String, String, Option<Color32>)> = vec![
            (
                "Stream".into(),
                format!(
                    "{}x{} @ {} · {:?}",
                    welcome.width, welcome.height, welcome.fps, welcome.codec
                ),
                None,
            ),
            ("Host".into(), welcome.host_name.clone(), None),
            ("Encoder".into(), welcome.encoder.clone(), None),
            ("Decoder".into(), dec.decoder.clone(), None),
            (
                "Latency".into(),
                format!(
                    "{} capture→shown (encode {:.1} ms, to client {}, decode {})",
                    ms(&self.latency_ms),
                    net.host.encode_ms,
                    ms(&self.network_ms),
                    ms(&self.decode_ms)
                ),
                None,
            ),
            (
                "FPS".into(),
                format!(
                    "{} shown · {:.0} received · {:.0} sent · {:.0} replaced",
                    self.shown.count(now),
                    net.fps,
                    net.host.fps,
                    self.replaced.sum(now)
                ),
                None,
            ),
            (
                "Arrival".into(),
                {
                    let (avg, max) = vs.arrival_gaps();
                    format!("gap avg {} max {}", opt_ms(avg), opt_ms(max))
                },
                None,
            ),
            (
                "UI".into(),
                format!(
                    "{} passes/s · cpu avg {} max {}",
                    self.passes.count(now),
                    ms(&self.pass_cpu_ms),
                    opt_ms(self.pass_cpu_ms.max())
                ),
                None,
            ),
            (
                "Display".into(),
                format!(
                    "upload {} · gap avg {} max {}",
                    ms(&self.upload_ms),
                    ms(&self.gap_ms),
                    opt_ms(self.gap_ms.max())
                ),
                None,
            ),
            (
                "Bitrate".into(),
                format!("{:.1} Mbps", net.bitrate_bps as f64 / 1e6),
                None,
            ),
            (
                "Network".into(),
                format!(
                    "RTT {:.1} ms · MTU {} B",
                    net.rtt.as_secs_f64() * 1000.0,
                    net.max_datagram
                ),
                None,
            ),
            (
                "Loss".into(),
                format!(
                    "{} frames lost · {} skipped · {} keyframe requests · {} decode errors",
                    net.frames_lost, net.frames_skipped, net.keyframe_requests, dec.errors
                ),
                (net.frames_lost > 0).then_some(Color32::from_rgb(0xd0, 0x8a, 0x1c)),
            ),
        ];
        if let Some((q, label)) = path {
            let color = match q {
                PathQuality::Direct => Color32::from_rgb(0x2f, 0xa8, 0x4f),
                PathQuality::Relayed => Color32::from_rgb(0xd0, 0x8a, 0x1c),
                PathQuality::Unknown => Color32::GRAY,
            };
            rows.push(("Path".into(), label, Some(color)));
        }
        if vs.to_local_us(0).is_none() {
            rows.push((
                "".into(),
                "Latency appears once the clocks are synced (about a second).".into(),
                None,
            ));
        }
        egui::Area::new(egui::Id::unique("stats-overlay"))
            .fixed_pos(full.min + vec2(10.0, 10.0))
            .interactable(false)
            .show(ui.ctx(), |ui| {
                Frame::new()
                    .fill(Color32::from_black_alpha(185))
                    .stroke(Stroke::new(1.0, Color32::from_white_alpha(30)))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::same(10))
                    .show(ui, |ui| {
                        egui::Grid::new("stats")
                            .num_columns(2)
                            .spacing(vec2(12.0, 3.0))
                            .show(ui, |ui| {
                                for (k, v, color) in rows {
                                    ui.label(
                                        RichText::new(k).monospace().small().color(Color32::GRAY),
                                    );
                                    ui.label(
                                        RichText::new(v)
                                            .monospace()
                                            .small()
                                            .color(color.unwrap_or(Color32::WHITE)),
                                    );
                                    ui.end_row();
                                }
                            });
                    });
            });
    }
}

/// Grows the window to show the stream at 1:1 where the screen allows,
/// keeping the stream's aspect ratio and leaving room for the menu bar/dock.
fn fit_window(ctx: &egui::Context, width: u32, height: u32) {
    let (fullscreen, monitor) = ctx.input(|i| {
        (
            i.viewport().fullscreen.unwrap_or(false),
            i.viewport().monitor_size,
        )
    });
    if fullscreen {
        return;
    }
    let ppp = ctx.pixels_per_point();
    let want = vec2(width as f32 / ppp, height as f32 / ppp);
    let room = monitor.map(|m| m * 0.9).unwrap_or(vec2(1600.0, 900.0));
    let scale = (room.x / want.x).min(room.y / want.y).min(1.0);
    ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(want * scale));
}

fn opt_ms(v: Option<f64>) -> String {
    v.map(|v| format!("{v:.1} ms"))
        .unwrap_or_else(|| "…".into())
}

fn centered(ui: &mut Ui, rect: Rect, add: impl FnOnce(&mut Ui)) {
    let inner = Rect::from_center_size(rect.center(), vec2(rect.width().min(460.0), 140.0));
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(inner)
            .layout(egui::Layout::top_down(egui::Align::Center)),
    );
    add(&mut child);
}
