//! GPU compositing and readback.
//!
//! This is the only path from a camera frame to an output, so the rules about
//! what may be shown live here and in `composite.wgsl`.

use phantom_core::{AlphaMask, BadFrame, Frame, ROOM_TOLERANCE};
use std::sync::{OnceLock, mpsc};
use std::time::{Duration, Instant};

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
    #[error(transparent)]
    BadFrame(#[from] BadFrame),
}

/// What to show.
#[derive(Clone, Copy)]
pub enum Look<'a> {
    /// The unmodified camera frame.
    Live(&'a Frame),
    /// The room without the person. `live` is used only if the mask was made from
    /// that very frame; otherwise the stored room is shown, or a slate without one.
    Hidden {
        live: Option<(&'a Frame, &'a AlphaMask)>,
        gain: [f32; 3],
    },
    /// A plain dark picture.
    Slate,
    /// Generated moving bars; clearly not a camera image.
    TestPattern { seconds: f32 },
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Params {
    gain: [f32; 3],
    look: u32,
    time: f32,
    tolerance: f32,
    _pad: [u32; 2],
}

pub fn adapters() -> Vec<wgpu::AdapterInfo> {
    pollster::block_on(instance().enumerate_adapters(wgpu::Backends::PRIMARY))
        .iter()
        .map(|a| a.get_info())
        .collect()
}

/// One for the whole process: creating several at once crashes inside the Vulkan loader.
fn instance() -> &'static wgpu::Instance {
    static INSTANCE: OnceLock<wgpu::Instance> = OnceLock::new();
    INSTANCE.get_or_init(|| {
        wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::PRIMARY,
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        })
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
    live: wgpu::Texture,
    room: wgpu::Texture,
    has_room: bool,
    mask: wgpu::Texture,
    output: wgpu::Texture,
    params: wgpu::Buffer,
    pipeline: wgpu::ComputePipeline,
    bind_group: wgpu::BindGroup,
    /// Readback buffers not in use. Finished `Pending`s send theirs back.
    free: mpsc::Receiver<wgpu::Buffer>,
    give_back: mpsc::Sender<wgpu::Buffer>,
}

/// Frames that can be on their way back from the GPU at once.
const READBACKS: usize = 3;
const MASK_SIDE: u32 = 192;

fn padded_row(width: u32) -> u32 {
    (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
}

fn extent(width: u32, height: u32) -> wgpu::Extent3d {
    wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    }
}

/// A composited frame being copied back from the GPU.
pub struct Pending {
    device: wgpu::Device,
    buffer: wgpu::Buffer,
    mapping: Mapping,
    submission: wgpu::SubmissionIndex,
    give_back: mpsc::Sender<wgpu::Buffer>,
    size: (u32, u32),
    id: u64,
    captured_at: Instant,
}

enum Mapping {
    Waiting(mpsc::Receiver<Result<(), wgpu::BufferAsyncError>>),
    Mapped,
    Failed,
}

fn readback_failed(e: impl std::fmt::Display) -> RenderError {
    RenderError::Readback(e.to_string())
}

impl Pending {
    /// Waits for the GPU. Call it away from the rendering thread.
    pub fn wait(mut self) -> Result<Frame, RenderError> {
        self.finish()?;
        let (width, height) = self.size;
        let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
        {
            let data = self.buffer.slice(..).get_mapped_range().map_err(readback_failed)?;
            for row in data.chunks_exact(padded_row(width) as usize) {
                rgba.extend_from_slice(&row[..width as usize * 4]);
            }
        }
        Ok(Frame::new(self.id, self.captured_at, width, height, rgba)?)
    }

    fn finish(&mut self) -> Result<(), RenderError> {
        let Mapping::Waiting(mapped) = std::mem::replace(&mut self.mapping, Mapping::Failed) else {
            return Ok(());
        };
        let wait = wgpu::PollType::Wait {
            submission_index: Some(self.submission.clone()),
            timeout: Some(Duration::from_secs(2)),
        };
        self.device.poll(wait).map_err(readback_failed)?;
        // Another thread's poll may be the one that runs the callback.
        mapped
            .recv_timeout(Duration::from_secs(2))
            .map_err(readback_failed)?
            .map_err(readback_failed)?;
        self.mapping = Mapping::Mapped;
        Ok(())
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        // Unmapping while another thread completes the mapping is a fatal error in
        // wgpu 30, so an unread picture is waited for as well.
        if matches!(self.mapping, Mapping::Waiting(_)) {
            let _ = self.finish();
        }
        // A buffer whose mapping failed is not used again.
        if matches!(self.mapping, Mapping::Mapped) {
            self.buffer.unmap();
            let _ = self.give_back.send(self.buffer.clone());
        }
    }
}

impl Renderer {
    pub fn new(device: wgpu::Device, queue: wgpu::Queue, width: u32, height: u32) -> Self {
        let texture = |label, size, format, usage| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: usage | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
        };
        let (full, rgba, upload) = (
            extent(width, height),
            wgpu::TextureFormat::Rgba8Unorm,
            wgpu::TextureUsages::COPY_DST,
        );
        let live = texture("live", full, rgba, upload);
        let room = texture("room", full, rgba, upload);
        let mask = texture(
            "mask",
            extent(MASK_SIDE, MASK_SIDE),
            wgpu::TextureFormat::R8Unorm,
            upload,
        );
        let output = texture(
            "output",
            full,
            rgba,
            wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::COPY_SRC,
        );
        let params = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("params"),
            size: size_of::<Params>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let (give_back, free) = mpsc::channel();
        for _ in 0..READBACKS {
            let _ = give_back.send(device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("readback"),
                size: padded_row(width) as u64 * height as u64,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }));
        }
        let module = device.create_shader_module(wgpu::include_wgsl!("../../../shaders/composite.wgsl"));
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("composite"),
            layout: None,
            module: &module,
            entry_point: Some("main"),
            compilation_options: Default::default(),
            cache: None,
        });
        let views = [&live, &room, &mask, &output].map(|t| t.create_view(&Default::default()));
        let entry = |binding, resource| wgpu::BindGroupEntry { binding, resource };
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("composite"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                entry(0, wgpu::BindingResource::TextureView(&views[0])),
                entry(1, wgpu::BindingResource::TextureView(&views[1])),
                entry(2, wgpu::BindingResource::TextureView(&views[2])),
                entry(3, wgpu::BindingResource::Sampler(&sampler)),
                entry(4, wgpu::BindingResource::TextureView(&views[3])),
                entry(5, params.as_entire_binding()),
            ],
        });
        Self {
            device,
            queue,
            size: (width, height),
            live,
            room,
            has_room: false,
            mask,
            output,
            params,
            pipeline,
            bind_group,
            free,
            give_back,
        }
    }

    /// Stores the picture of the empty room.
    pub fn set_room(&mut self, room: &Frame) -> Result<(), RenderError> {
        self.upload(&self.room, room)?;
        self.has_room = true;
        Ok(())
    }

    /// Composites one picture and starts copying it back. Returns `None`, skipping
    /// the picture, if every readback buffer is still busy.
    pub fn compose(&self, look: Look) -> Result<Option<Pending>, RenderError> {
        let (mut gain, mut time) = ([1.0; 3], 0.0);
        let mut source = None;
        let code = match look {
            Look::Live(frame) => {
                self.upload(&self.live, frame)?;
                source = Some(frame);
                0
            }
            Look::Hidden { gain: g, live } if self.has_room => {
                gain = g;
                let usable = |(f, m): &(&Frame, &AlphaMask)| {
                    m.frame_id == f.id
                        && (m.width, m.height) == (MASK_SIDE, MASK_SIDE)
                        && m.values.len() == (MASK_SIDE * MASK_SIDE) as usize
                };
                source = live.map(|(f, _)| f);
                match live.filter(usable) {
                    Some((frame, mask)) => {
                        self.upload(&self.live, frame)?;
                        self.upload_mask(mask);
                        1
                    }
                    None => 2,
                }
            }
            Look::TestPattern { seconds } => {
                time = seconds;
                3
            }
            Look::Hidden { .. } | Look::Slate => 4,
        };
        let Ok(buffer) = self.free.try_recv() else {
            return Ok(None);
        };
        let params = Params {
            gain,
            look: code,
            time,
            tolerance: ROOM_TOLERANCE,
            _pad: [0; 2],
        };
        self.queue.write_buffer(&self.params, 0, bytemuck::bytes_of(&params));

        let (width, height) = self.size;
        let mut encoder = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.bind_group, &[]);
            pass.dispatch_workgroups(width.div_ceil(8), height.div_ceil(8), 1);
        }
        let layout = wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(padded_row(width)),
            rows_per_image: None,
        };
        encoder.copy_texture_to_buffer(
            self.output.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout,
            },
            self.output.size(),
        );
        let submission = self.queue.submit([encoder.finish()]);
        let (tx, mapped) = mpsc::channel();
        buffer.slice(..).map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        Ok(Some(Pending {
            device: self.device.clone(),
            buffer,
            mapping: Mapping::Waiting(mapped),
            submission,
            give_back: self.give_back.clone(),
            size: self.size,
            id: source.map_or(0, |f| f.id),
            captured_at: source.map_or_else(Instant::now, |f| f.captured_at),
        }))
    }

    fn upload(&self, texture: &wgpu::Texture, frame: &Frame) -> Result<(), RenderError> {
        let got = (frame.width, frame.height);
        if got != self.size {
            return Err(RenderError::Size { got, want: self.size });
        }
        self.write(texture, &frame.rgba, frame.width * 4);
        Ok(())
    }

    fn upload_mask(&self, mask: &AlphaMask) {
        // NaN counts as person, the safe side.
        let to_byte = |&v: &f32| if v.is_nan() { 255 } else { (v * 255.0).round() as u8 };
        self.write(
            &self.mask,
            &mask.values.iter().map(to_byte).collect::<Vec<_>>(),
            MASK_SIDE,
        );
    }

    fn write(&self, texture: &wgpu::Texture, bytes: &[u8], bytes_per_row: u32) {
        let layout = wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(bytes_per_row),
            rows_per_image: None,
        };
        self.queue
            .write_texture(texture.as_image_copy(), bytes, layout, texture.size());
    }
}

// These need a real GPU: `cargo test -- --ignored`.
#[cfg(test)]
mod tests {
    use super::*;

    fn renderer(width: u32, height: u32) -> Renderer {
        let (_, device, queue) = headless_device().unwrap();
        Renderer::new(device, queue, width, height)
    }

    fn noise(id: u64, width: u32, height: u32, mut seed: u32) -> Frame {
        let mut next = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 24) as u8
        };
        let rgba = (0..width * height)
            .flat_map(|_| [next(), next(), next(), 255])
            .collect();
        Frame::new(id, Instant::now(), width, height, rgba).unwrap()
    }

    fn mask(frame_id: u64, value: f32) -> AlphaMask {
        AlphaMask {
            frame_id,
            width: 192,
            height: 192,
            values: vec![value; 192 * 192],
        }
    }

    fn show(r: &Renderer, look: Look) -> Vec<u8> {
        r.compose(look).unwrap().unwrap().wait().unwrap().rgba
    }

    fn worst_difference(a: &[u8], b: &[u8]) -> u8 {
        a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).max().unwrap()
    }

    #[test]
    #[ignore = "needs a hardware GPU"]
    fn live_is_exact_with_padded_rows() {
        // 350 * 4 is not a multiple of 256, and neither side is a multiple of 8.
        let r = renderer(350, 197);
        for id in 1..=4 {
            let frame = noise(id, 350, 197, id as u32);
            assert!(show(&r, Look::Live(&frame)) == frame.rgba);
        }
    }

    #[test]
    #[ignore = "needs a hardware GPU"]
    fn hidden_never_strays_from_the_room_even_if_the_mask_misses_the_person() {
        let mut r = renderer(256, 256);
        let room = noise(1, 256, 256, 5);
        r.set_room(&room).unwrap();
        // Anything at all in front of the camera, and a mask claiming nobody is there.
        for id in 2..6 {
            let live = noise(id, 256, 256, id as u32 * 99);
            let out = show(
                &r,
                Look::Hidden {
                    live: Some((&live, &mask(id, 0.0))),
                    gain: [1.0; 3],
                },
            );
            let limit = (ROOM_TOLERANCE * 255.0).ceil() as u8;
            assert!(worst_difference(&out, &room.rgba) <= limit);
            assert!(worst_difference(&out, &live.rgba) > 200);
        }
    }

    #[test]
    #[ignore = "needs a hardware GPU"]
    fn hidden_without_a_usable_mask_shows_only_the_room() {
        let mut r = renderer(64, 64);
        let room = noise(1, 64, 64, 5);
        // Nearly identical to the room, so only the mask rules can keep it out.
        let mut live = room.clone();
        live.id = 9;
        live.rgba.iter_mut().for_each(|v| *v = v.saturating_add(4));
        r.set_room(&room).unwrap();
        let (stale, person, nan) = (mask(8, 0.0), mask(9, 1.0), mask(9, f32::NAN));
        let small = AlphaMask {
            frame_id: 9,
            width: 2,
            height: 2,
            values: vec![0.0; 4],
        };
        for bad in [None, Some(&stale), Some(&person), Some(&nan), Some(&small)] {
            let out = show(
                &r,
                Look::Hidden {
                    live: bad.map(|m| (&live, m)),
                    gain: [1.0; 3],
                },
            );
            assert!(out == room.rgba);
        }
        // A good mask does let the live background through.
        let out = show(
            &r,
            Look::Hidden {
                live: Some((&live, &mask(9, 0.0))),
                gain: [1.0; 3],
            },
        );
        assert!(out == live.rgba);
    }

    #[test]
    #[ignore = "needs a hardware GPU"]
    fn hidden_without_a_room_is_a_slate() {
        let r = renderer(64, 64);
        let live = noise(1, 64, 64, 3);
        let slate = show(&r, Look::Slate);
        assert!(slate.as_chunks::<4>().0.iter().all(|p| p == &slate[..4]));
        assert!(
            show(
                &r,
                Look::Hidden {
                    live: Some((&live, &mask(1, 0.0))),
                    gain: [1.0; 3]
                }
            ) == slate
        );
    }

    #[test]
    #[ignore = "needs a hardware GPU"]
    fn readback_is_bounded_and_buffers_are_reused() {
        let r = renderer(64, 64);
        let mut pending: Vec<_> = (0..READBACKS)
            .map(|_| r.compose(Look::Slate).unwrap().unwrap())
            .collect();
        assert!(r.compose(Look::Slate).unwrap().is_none());
        // Dropped without waiting, as at shutdown.
        drop(pending.pop());
        assert!(r.compose(Look::Slate).unwrap().unwrap().wait().is_ok());
        for p in pending {
            p.wait().unwrap();
        }
        assert!(r.compose(Look::Live(&noise(1, 32, 64, 1))).is_err());
        let bars = |seconds| show(&r, Look::TestPattern { seconds });
        assert!(bars(0.0) != bars(0.5));
    }

    /// Dropping one while another thread's submit is completing its mapping used to crash wgpu.
    #[test]
    #[ignore = "needs a hardware GPU"]
    fn pictures_can_be_dropped_unread_while_others_are_made() {
        let r = renderer(64, 64);
        let (tx, rx) = mpsc::channel::<Pending>();
        let dropper = std::thread::spawn(move || {
            for (i, pending) in rx.into_iter().enumerate() {
                // Sweep across the time a mapping takes.
                std::thread::sleep(Duration::from_micros(i as u64 % 40 * 20));
                drop(pending);
            }
        });
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(4) {
            if let Some(pending) = r.compose(Look::Slate).unwrap() {
                let _ = tx.send(pending);
            }
        }
        drop(tx);
        dropper.join().unwrap();
        assert!(r.compose(Look::Slate).unwrap().is_some(), "readback buffers were lost");
    }
}
