//! Native preview window. It never sends anything to a virtual camera.

use eframe::egui;
use phantom_capture::CaptureThread;
use phantom_render::{Mode, Renderer};
use std::time::{Duration, Instant};

pub fn run_preview(capture: CaptureThread) -> eframe::Result {
    eframe::run_native(
        "PhantomCam preview",
        eframe::NativeOptions {
            renderer: eframe::Renderer::Wgpu,
            ..Default::default()
        },
        Box::new(|cc| {
            let gpu = cc.wgpu_render_state.as_ref().ok_or("no GPU renderer")?;
            let (width, height) = capture.size;
            // Same device as egui, so the preview needs no readback.
            let renderer = Renderer::new(gpu.device.clone(), gpu.queue.clone(), width, height);
            let texture = gpu.renderer.write().register_native_texture(
                &gpu.device,
                &renderer.output_view(),
                eframe::wgpu::FilterMode::Linear,
            );
            let adapter = gpu.adapter.get_info().name;
            Ok(Box::new(Preview {
                capture,
                renderer,
                texture,
                adapter,
                status: String::new(),
                frames: 0,
                since: Instant::now(),
                fps: 0.0,
            }))
        }),
    )
}

struct Preview {
    capture: CaptureThread,
    renderer: Renderer,
    texture: egui::TextureId,
    adapter: String,
    status: String,
    frames: u32,
    since: Instant,
    fps: f32,
}

impl eframe::App for Preview {
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        if let Some(frame) = self.capture.frames.take(Duration::ZERO) {
            match self.renderer.render(&frame, Mode::Passthrough, 0.0) {
                Ok(()) => self.frames += 1,
                Err(e) => self.status = e.to_string(),
            }
        } else if self.capture.frames.is_closed() {
            self.status = "Capture stopped. Close this window and check the camera.".into();
        }
        let elapsed = self.since.elapsed().as_secs_f32();
        if elapsed >= 1.0 {
            self.fps = self.frames as f32 / elapsed;
            (self.frames, self.since) = (0, Instant::now());
        }

        ui.label(format!(
            "{} | {} | {:.1} fps",
            self.capture.description, self.adapter, self.fps
        ));
        ui.label("Local preview only: nothing is being broadcast.");
        if !self.status.is_empty() {
            ui.colored_label(egui::Color32::LIGHT_RED, &self.status);
        }
        let (width, height) = self.capture.size;
        let image = egui::load::SizedTexture::new(self.texture, [width as f32, height as f32]);
        ui.add(egui::Image::new(image).shrink_to_fit());
        ui.request_repaint();
    }
}
