//! GPU frame processing and readback.

use phantom_core::Frame;
use std::sync::mpsc;
use std::time::Duration;

#[derive(Debug, thiserror::Error)]
pub enum RenderError {
    #[error("no hardware GPU adapter found (software renderers are refused)")]
    NoAdapter,
    #[error("GPU device request failed: {0}")]
    Device(#[from] wgpu::RequestDeviceError),
    #[error("GPU readback failed: {0}")]
    Readback(String),
    #[error("frame is {got:?}, renderer was built for {want:?}")]
    Size { got: (u32, u32), want: (u32, u32) },
}

/// What the compute pass writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Passthrough,
    /// Generated moving bars; clearly not a camera image.
    TestPattern,
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Params {
    mode: u32,
    time: f32,
    _pad: [u32; 2],
}

pub fn adapters() -> Vec<wgpu::AdapterInfo> {
    pollster::block_on(instance().enumerate_adapters(wgpu::Backends::PRIMARY))
        .iter()
        .map(|a| a.get_info())
        .collect()
}

fn instance() -> wgpu::Instance {
    wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::PRIMARY,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    })
}

/// Opens a device without a window, for the CLI and tests.
pub fn headless_device() -> Result<(wgpu::AdapterInfo, wgpu::Device, wgpu::Queue), RenderError> {
    let adapter = pollster::block_on(instance().request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        ..Default::default()
    }))
    .map_err(|_| RenderError::NoAdapter)?;
    let info = adapter.get_info();
    if info.device_type == wgpu::DeviceType::Cpu {
        return Err(RenderError::NoAdapter);
    }
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default()))?;
    Ok((info, device, queue))
}

pub struct Renderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    size: (u32, u32),
    source: wgpu::Texture,
    output: wgpu::Texture,
    params: wgpu::Buffer,
    readback: wgpu::Buffer,
    pipeline: wgpu::ComputePipeline,
    bind_group: wgpu::BindGroup,
}

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

fn padded_row(width: u32) -> u32 {
    (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
}

impl Renderer {
    pub fn new(device: wgpu::Device, queue: wgpu::Queue, width: u32, height: u32) -> Self {
        let size = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let texture = |label, usage| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: FORMAT,
                usage: usage | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
        };
        let source = texture("source", wgpu::TextureUsages::COPY_DST);
        let output = texture(
            "output",
            wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::COPY_SRC,
        );
        let params = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("params"),
            size: size_of::<Params>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("readback"),
            size: padded_row(width) as u64 * height as u64,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let module = device.create_shader_module(wgpu::include_wgsl!("../../../shaders/composite.wgsl"));
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("composite"),
            layout: None,
            module: &module,
            entry_point: Some("main"),
            compilation_options: Default::default(),
            cache: None,
        });
        let view = |t: &wgpu::Texture| t.create_view(&Default::default());
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("composite"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view(&source)),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&view(&output)),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: params.as_entire_binding(),
                },
            ],
        });
        Self {
            device,
            queue,
            size: (width, height),
            source,
            output,
            params,
            readback,
            pipeline,
            bind_group,
        }
    }

    /// The processed frame, for showing in a UI that shares this device.
    pub fn output_view(&self) -> wgpu::TextureView {
        self.output.create_view(&Default::default())
    }

    /// Processes `frame` into the output texture without reading it back.
    pub fn render(&self, frame: &Frame, mode: Mode, time: f32) -> Result<(), RenderError> {
        self.submit(frame, mode, time, false)
    }

    /// Processes `frame` and copies the result to `out` as tightly packed RGBA.
    pub fn render_to(&self, frame: &Frame, mode: Mode, time: f32, out: &mut Vec<u8>) -> Result<(), RenderError> {
        self.submit(frame, mode, time, true)?;
        let (tx, rx) = mpsc::channel();
        self.readback.slice(..).map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        let fail = |e: &dyn std::fmt::Display| RenderError::Readback(e.to_string());
        self.device
            .poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: Some(Duration::from_secs(2)),
            })
            .map_err(|e| fail(&e))?;
        rx.try_recv().map_err(|e| fail(&e))?.map_err(|e| fail(&e))?;
        {
            let data = self.readback.slice(..).get_mapped_range().map_err(|e| fail(&e))?;
            out.clear();
            for row in data.chunks_exact(padded_row(self.size.0) as usize) {
                out.extend_from_slice(&row[..self.size.0 as usize * 4]);
            }
        }
        self.readback.unmap();
        Ok(())
    }

    fn submit(&self, frame: &Frame, mode: Mode, time: f32, read: bool) -> Result<(), RenderError> {
        let (width, height) = self.size;
        if (frame.width, frame.height) != self.size {
            return Err(RenderError::Size {
                got: (frame.width, frame.height),
                want: self.size,
            });
        }
        let params = Params {
            mode: (mode == Mode::TestPattern) as u32,
            time,
            _pad: [0; 2],
        };
        self.queue.write_buffer(&self.params, 0, bytemuck::bytes_of(&params));
        self.queue.write_texture(
            self.source.as_image_copy(),
            &frame.rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 4),
                rows_per_image: None,
            },
            self.source.size(),
        );
        let mut encoder = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.bind_group, &[]);
            pass.dispatch_workgroups(width.div_ceil(8), height.div_ceil(8), 1);
        }
        if read {
            encoder.copy_texture_to_buffer(
                self.output.as_image_copy(),
                wgpu::TexelCopyBufferInfo {
                    buffer: &self.readback,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(padded_row(width)),
                        rows_per_image: None,
                    },
                },
                self.output.size(),
            );
        }
        self.queue.submit([encoder.finish()]);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn noise(width: u32, height: u32) -> Frame {
        let rgba = (0..width * height)
            .flat_map(|i| [(i * 7) as u8, (i * 13) as u8, (i / 3) as u8, 255])
            .collect();
        Frame::new(0, Instant::now(), width, height, rgba).unwrap()
    }

    // Needs a real GPU: `cargo test -- --ignored`.
    #[test]
    #[ignore = "needs a hardware GPU"]
    fn passthrough_is_exact_with_padded_rows() {
        let (_, device, queue) = headless_device().unwrap();
        // 350 * 4 is not a multiple of 256, and neither side is a multiple of 8.
        let frame = noise(350, 197);
        let renderer = Renderer::new(device, queue, 350, 197);
        let mut out = Vec::new();
        for _ in 0..3 {
            renderer.render_to(&frame, Mode::Passthrough, 0.0, &mut out).unwrap();
            assert!(out == frame.rgba);
        }
    }

    #[test]
    #[ignore = "needs a hardware GPU"]
    fn test_pattern_moves_and_wrong_size_is_refused() {
        let (_, device, queue) = headless_device().unwrap();
        let renderer = Renderer::new(device, queue, 64, 64);
        let (mut a, mut b) = (Vec::new(), Vec::new());
        renderer
            .render_to(&noise(64, 64), Mode::TestPattern, 0.0, &mut a)
            .unwrap();
        renderer
            .render_to(&noise(64, 64), Mode::TestPattern, 0.5, &mut b)
            .unwrap();
        assert!(a != b);
        assert!(matches!(
            renderer.render(&noise(32, 64), Mode::Passthrough, 0.0),
            Err(RenderError::Size { .. })
        ));
    }
}
