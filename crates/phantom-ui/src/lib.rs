//! The application window: processed preview and manual controls.

use eframe::egui;
use phantom_engine::{Command, Engine, Status};
use std::time::{Duration, Instant};

/// The GPU the window runs on. The engine uses the same one, so the preview needs no readback.
pub struct Gpu {
    pub device: eframe::wgpu::Device,
    pub queue: eframe::wgpu::Queue,
}

/// Opens the window. `start` builds the engine and returns the picture to show with
/// its size. `broadcasting_to` names the virtual camera in use, if any.
pub fn run(
    broadcasting_to: Option<String>,
    start: impl FnOnce(Gpu) -> Result<(Engine, eframe::wgpu::TextureView, (u32, u32)), String>,
) -> eframe::Result {
    eframe::run_native(
        "PhantomCam",
        eframe::NativeOptions {
            renderer: eframe::Renderer::Wgpu,
            ..Default::default()
        },
        Box::new(|cc| {
            let gpu = cc.wgpu_render_state.as_ref().ok_or("no GPU renderer")?;
            let (engine, view, size) = start(Gpu {
                device: gpu.device.clone(),
                queue: gpu.queue.clone(),
            })?;
            let texture =
                gpu.renderer
                    .write()
                    .register_native_texture(&gpu.device, &view, eframe::wgpu::FilterMode::Linear);
            Ok(Box::new(App {
                engine,
                texture,
                size,
                broadcasting_to,
                countdown: None,
                fps: (Instant::now(), 0, 0.0),
            }))
        }),
    )
}

struct App {
    engine: Engine,
    texture: egui::TextureId,
    size: (u32, u32),
    broadcasting_to: Option<String>,
    /// When calibration starts, giving the user time to leave the picture.
    countdown: Option<Instant>,
    /// Start of the current measurement, frames counted by then, last result.
    fps: (Instant, u64, f32),
}

const LEAVE_TIME: Duration = Duration::from_secs(6);

impl App {
    fn controls(&mut self, ui: &mut egui::Ui, status: &Status) {
        let pressed = |key| ui.input(|i| i.key_pressed(key));
        let (space, b, r) = (pressed(egui::Key::Space), pressed(egui::Key::B), pressed(egui::Key::R));
        ui.horizontal(|ui| {
            let label = if status.hidden {
                "Reappear (Space)"
            } else {
                "Disappear (Space)"
            };
            let hide = ui.add_enabled(status.has_room, egui::Button::new(label));
            if hide.on_disabled_hover_text("Calibrate the empty room first").clicked() || (space && status.has_room) {
                self.engine.send(Command::ToggleHidden);
            }
            let label = if status.blank { "Show video (B)" } else { "Blank (B)" };
            if ui.button(label).clicked() || b {
                self.engine.send(Command::SetBlank(!status.blank));
            }
            if ui.button("Reset to live (R)").clicked() || r {
                self.countdown = None;
                self.engine.send(Command::Reset);
            }
            ui.separator();
            match (self.countdown, status.calibrating) {
                (Some(at), _) => {
                    let left = at.saturating_duration_since(Instant::now());
                    ui.label(format!("Leave the picture: {}", left.as_secs() + 1));
                    if ui.button("Cancel").clicked() {
                        self.countdown = None;
                    } else if left.is_zero() {
                        self.countdown = None;
                        self.engine.send(Command::Calibrate { ignore_person: false });
                    }
                }
                (None, Some(progress)) => {
                    ui.add(
                        egui::ProgressBar::new(progress)
                            .desired_width(160.0)
                            .text("Learning the room"),
                    );
                }
                (None, None) => {
                    if ui.button("Calibrate empty room").clicked() {
                        self.countdown = Some(Instant::now() + LEAVE_TIME);
                    }
                    if status.person_seen && ui.button("The room was empty, use it anyway").clicked() {
                        self.engine.send(Command::Calibrate { ignore_person: true });
                    }
                }
            }
        });
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        let status = self.engine.status();
        let (since, counted, _) = self.fps;
        if since.elapsed() >= Duration::from_secs(1) {
            let rate = (status.frames - counted) as f32 / since.elapsed().as_secs_f32();
            self.fps = (Instant::now(), status.frames, rate);
        }
        egui::CentralPanel::default().show(ui, |ui| {
            let red = egui::Color32::LIGHT_RED;
            match (&self.broadcasting_to, &status.output_error) {
                (Some(device), None) => ui.colored_label(red, format!("BROADCASTING to {device}")),
                (Some(device), Some(e)) => ui.colored_label(red, format!("Broadcast to {device} stopped: {e}")),
                (None, _) => ui.label("Preview only: nothing is being broadcast"),
            };
            let state = match (status.blank, status.hidden) {
                (true, _) => "Blanked",
                (false, true) => "Hidden",
                (false, false) => "Visible",
            };
            ui.label(format!("{state} | {} | {:.0} fps", status.camera, self.fps.2));
            self.controls(ui, &status);
            if !self.engine.is_running() {
                ui.colored_label(red, "The video engine stopped. Restart PhantomCam.");
            } else if let Some(message) = &status.message {
                ui.colored_label(egui::Color32::YELLOW, message);
            }
            let image = egui::load::SizedTexture::new(self.texture, [self.size.0 as f32, self.size.1 as f32]);
            ui.add(egui::Image::new(image).shrink_to_fit());
        });
        ui.request_repaint_after(Duration::from_millis(16));
    }
}
