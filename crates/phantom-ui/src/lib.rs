//! The application window: processed preview and manual controls.

use eframe::egui;
use phantom_engine::{Command, Engine, Phase, SnapCalibration, Status};
use std::time::{Duration, Instant};

/// Opens the window. `broadcasting_to` names the virtual camera in use, if any.
///
/// The engine keeps its own GPU device: wgpu cannot configure a window while
/// another thread submits work to the same device, and crashes on resize.
pub fn run(engine: Engine, broadcasting_to: Option<String>) -> eframe::Result {
    eframe::run_native(
        "PhantomCam",
        eframe::NativeOptions {
            renderer: eframe::Renderer::Wgpu,
            ..Default::default()
        },
        Box::new(|_| {
            Ok(Box::new(App {
                engine,
                picture: None,
                broadcasting_to,
                countdown: None,
                fps: (Instant::now(), 0, 0.0),
            }))
        }),
    )
}

struct App {
    engine: Engine,
    picture: Option<egui::TextureHandle>,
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
            let label = if status.view.hidden {
                "Reappear (Space)"
            } else {
                "Disappear (Space)"
            };
            let hide = ui.add_enabled(status.view.has_room, egui::Button::new(label));
            if hide.on_disabled_hover_text("Calibrate the empty room first").clicked()
                || (space && status.view.has_room)
            {
                self.engine.send(Command::ToggleHidden);
            }
            let label = if status.view.blank {
                "Show video (B)"
            } else {
                "Blank (B)"
            };
            if ui.button(label).clicked() || b {
                self.engine.send(Command::SetBlank(!status.view.blank));
            }
            if ui.button("Reset to live (R)").clicked() || r {
                self.countdown = None;
                self.engine.send(Command::Reset);
            }
            let mut live = status.view.live_background;
            let hint = "While hidden, blend in live pixels that look like the room. Livelier, but not private: \
                        you could be faintly visible if you are dressed like the wall.";
            if ui
                .checkbox(&mut live, "Live background (not private)")
                .on_hover_text(hint)
                .changed()
            {
                self.engine.send(Command::SetLiveBackground(live));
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

    fn snap_controls(&self, ui: &mut egui::Ui, status: &Status) {
        ui.horizontal(|ui| {
            let mut armed = status.view.armed;
            let hint = "Listens for finger snaps in view of the camera. The microphone is open only while this is on.";
            if ui
                .checkbox(&mut armed, "Snap to disappear and reappear")
                .on_hover_text(hint)
                .changed()
            {
                self.engine.send(Command::SetArmed(armed));
            }
            let learning = status.view.learning_snaps;
            if ui.button(if learning { "Cancel" } else { "Learn my snap" }).clicked() {
                self.engine.send(Command::LearnSnaps(!learning));
            }
            if learning {
                ui.label(match status.snaps_learned {
                    None => "Listening to the room, stay quiet".into(),
                    Some(n) => format!("Snap in view of the camera: {n} of {}", SnapCalibration::SNAPS),
                });
            }
            if status.view.uses_snaps() {
                ui.label(match (status.hand_seen, status.snap_phase) {
                    (false, _) => "No hand in view",
                    (true, Phase::Ready) => "Ready to snap",
                    (true, _) => "Hand in view",
                });
                if let Some(e) = &status.microphone_error {
                    let text = format!("Judging snaps by movement alone, less reliable: {e}");
                    ui.colored_label(egui::Color32::YELLOW, text);
                }
            }
        });
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        let status = self.engine.status();
        if let Some(frame) = self.engine.preview.take(Duration::ZERO) {
            let size = [frame.width as usize, frame.height as usize];
            // Always opaque, so premultiplied is the same thing and quicker.
            let image = egui::ColorImage::from_rgba_premultiplied(size, &frame.rgba);
            match &mut self.picture {
                Some(picture) => picture.set(image, egui::TextureOptions::LINEAR),
                None => self.picture = Some(ui.ctx().load_texture("preview", image, egui::TextureOptions::LINEAR)),
            }
        }
        let (since, counted, _) = self.fps;
        if since.elapsed() >= Duration::from_secs(1) {
            let rate = (status.frames - counted) as f32 / since.elapsed().as_secs_f32();
            self.fps = (Instant::now(), status.frames, rate);
        }
        egui::CentralPanel::default().show(ui, |ui| {
            let red = egui::Color32::LIGHT_RED;
            match (&self.broadcasting_to, &status.output_error) {
                (Some(device), None) if status.output_stuck => {
                    ui.colored_label(red, format!("{device} is not accepting video"))
                }
                (Some(device), None) => ui.colored_label(red, format!("BROADCASTING to {device}")),
                (Some(device), Some(e)) => ui.colored_label(red, format!("Broadcast to {device} stopped: {e}")),
                (None, _) => ui.label("Preview only: nothing is being broadcast"),
            };
            let state = match (status.view.blank, status.view.hidden) {
                (true, _) => "Blanked",
                (false, true) => "Hidden",
                (false, false) => "Visible",
            };
            ui.label(format!("{state} | {} | {:.0} fps", status.camera, self.fps.2));
            self.controls(ui, &status);
            self.snap_controls(ui, &status);
            if status.stuck_cameras > 0 {
                ui.colored_label(
                    red,
                    format!("{} camera connections are stuck in the driver", status.stuck_cameras),
                );
            }
            if !self.engine.is_running() {
                ui.colored_label(red, "The video engine stopped. Restart PhantomCam.");
            } else if let Some(message) = &status.message {
                ui.colored_label(egui::Color32::YELLOW, message);
            }
            if let Some(picture) = &self.picture {
                ui.add(egui::Image::new(picture).shrink_to_fit());
            }
        });
        ui.request_repaint_after(Duration::from_millis(16));
    }
}
