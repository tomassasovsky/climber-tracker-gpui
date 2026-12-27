//! Draws frames on the graphics chip of any computer, for the screen and for export.
//!
//! Frames come from ordinary memory and pictures go back there. `metal.rs` avoids both copies, but only works on a Mac.

use crate::{
    convert::Bgra,
    lut::Lut,
    render::{Geometry, Shot, empty},
};
use anyhow::{Context, ensure};
use ffmpeg_next::{format::Pixel, frame::Video};
use std::sync::Arc;

/// Ways to draw that need a graphics chip, best first. To compare them, or to get around a broken driver, the
/// environment variable CLIMBER_TRACKER_DRAWING can be set to `wgpu` or `processor`.
#[derive(Clone, Copy, PartialEq)]
pub enum Drawing {
    Metal,
    Wgpu,
}

impl Drawing {
    pub fn is_allowed(self) -> bool {
        match std::env::var("CLIMBER_TRACKER_DRAWING").as_deref() {
            Ok("processor") => false,
            Ok("wgpu") => self == Self::Wgpu,
            _ => true,
        }
    }
}

pub struct Chip {
    device: wgpu::Device,
    queue: wgpu::Queue,
    screen: wgpu::ComputePipeline,
    film: wgpu::ComputePipeline,
    lut: Option<(Arc<Lut>, wgpu::Buffer)>,
    /// Stands in for the LUT when there is none.
    nothing: wgpu::Buffer,
    /// Not in use now.
    desks: Vec<Desk>,
}

/// The memory that drawing one picture takes. It is used again, because getting new memory takes longer than drawing.
struct Desk {
    made_for: Sizes,
    numbers: wgpu::Buffer,
    /// Where the processor puts a frame. Open for writing while the desk is not in use.
    inbox: wgpu::Buffer,
    planes: Vec<wgpu::Texture>,
    /// Where the picture is drawn.
    output: wgpu::Buffer,
    /// Where the processor reads it.
    outbox: wgpu::Buffer,
}

#[derive(Clone, PartialEq)]
struct Sizes {
    planes: Vec<PlaneSize>,
    output: u64,
}

#[derive(Clone, PartialEq)]
struct PlaneSize {
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
    /// Where the plane starts in the inbox.
    offset: u64,
    /// The bytes in a row with samples, and from one row of the inbox to the next.
    row: usize,
    stride: usize,
}

type Mapped = flume::Receiver<Result<(), wgpu::BufferAsyncError>>;

/// A picture that the graphics chip is working on.
pub struct Pending {
    desk: Desk,
    done: Mapped,
    width: usize,
    height: usize,
    /// Whether a film has 10 bits, and None for the screen.
    film: Option<bool>,
}

impl Chip {
    /// None if there is no graphics chip. A driver that only imitates one is slower than `render`.
    pub fn find() -> Option<Self> {
        if !Drawing::Wgpu.is_allowed() {
            return None;
        }
        Self::new()
            .inspect_err(|error| log::warn!("drawing on the processor: {error:#}"))
            .ok()
    }

    fn new() -> anyhow::Result<Self> {
        let chip = Self::any()?;
        ensure!(
            chip.1 != wgpu::DeviceType::Cpu,
            "the graphics driver runs on the processor"
        );
        Ok(chip.0)
    }

    fn any() -> anyhow::Result<(Self, wgpu::DeviceType)> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            ..Default::default()
        }))?;
        let about = adapter.get_info();
        log::info!("drawing with {} ({:?})", about.name, about.backend);
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                required_limits:
                    wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits()),
                ..Default::default()
            }))?;
        // Reading a picture fails after such an error, and the caller then draws on the processor.
        device.on_uncaptured_error(Arc::new(|error| log::error!("graphics chip: {error}")));
        let module = device.create_shader_module(wgpu::include_wgsl!("chip.wgsl"));
        let pipeline = |name| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(name),
                layout: None,
                module: &module,
                entry_point: Some(name),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        let chip = Self {
            screen: pipeline("draw_for_screen"),
            film: pipeline("draw_for_film"),
            nothing: lut_buffer(&device, &queue, &[[0.; 4]]),
            desks: vec![],
            lut: None,
            device,
            queue,
        };
        Ok((chip, about.device_type))
    }

    /// Draws a frame for the screen.
    pub fn draw(&mut self, frame: &Video, turns: u8, shot: &Shot) -> anyhow::Result<Bgra> {
        let pending = self.start(frame, turns, shot, None)?;
        self.read(pending, |data| Bgra {
            width: shot.width,
            height: shot.height,
            data: data.to_vec(),
        })
    }

    /// Starts to draw a frame for an encoder, as P010 (`deep`) or NV12. The size must be even. Several frames can be in
    /// the works; all of them are finished sooner that way.
    pub fn start_film(
        &mut self,
        frame: &Video,
        turns: u8,
        shot: &Shot,
        deep: bool,
    ) -> anyhow::Result<Pending> {
        ensure!(
            shot.width % 2 == 0 && shot.height % 2 == 0,
            "the size must be even"
        );
        self.start(frame, turns, shot, Some(deep))
    }

    /// Waits for a picture that was started with `start_film`.
    pub fn finish_film(&mut self, pending: Pending) -> anyhow::Result<Video> {
        let (width, height) = (pending.width, pending.height);
        let deep = pending.film.context("this picture is for the screen")?;
        let row = film_row(width, deep) as usize * 4;
        let bytes = width * if deep { 2 } else { 1 };
        self.read(pending, |data| {
            let mut out = empty(deep, width, height);
            let (light, colours) = data.split_at(row * height);
            for (plane, from) in [light, colours].into_iter().enumerate() {
                let stride = out.stride(plane);
                let rows = out.data_mut(plane).chunks_mut(stride);
                for (to, from) in rows.zip(from.chunks(row)) {
                    to[..bytes].copy_from_slice(&from[..bytes])
                }
            }
            out
        })
    }

    fn start(
        &mut self,
        frame: &Video,
        turns: u8,
        shot: &Shot,
        film: Option<bool>,
    ) -> anyhow::Result<Pending> {
        let stored = Stored::of(frame.format())?;
        if let Some((lut, _)) = &shot.grade
            && !self.lut.as_ref().is_some_and(|(l, _)| Arc::ptr_eq(l, lut))
        {
            let buffer = lut_buffer(&self.device, &self.queue, lut.values());
            self.lut = Some((lut.clone(), buffer))
        }
        let (width, height) = (shot.width, shot.height);
        let words = match film {
            Some(deep) => film_row(width, deep) as usize * (height + height / 2),
            None => width * height,
        };
        let sizes = Sizes {
            planes: stored.planes(frame.width(), frame.height()),
            output: words as u64 * 4,
        };
        self.desks.retain(|desk| desk.made_for == sizes);
        let desk = match self.desks.pop() {
            Some(desk) => desk,
            None => Desk::new(&self.device, sizes),
        };
        desk.put(frame)?;

        let deep = film.unwrap_or(false);
        let own = [
            width as u32,
            height as u32,
            film_row(width, deep),
            deep as u32,
            stored.split as u32,
            0,
            0,
            0,
        ];
        let size = (frame.width() as usize, frame.height() as usize);
        let numbers: Vec<u8> = Geometry::new(size, turns, shot, stored.ten_bits)
            .words()
            .into_iter()
            .chain(own)
            .flat_map(u32::to_le_bytes)
            .collect();
        self.queue.write_buffer(&desk.numbers, 0, &numbers);

        let (pipeline, block) = match film {
            Some(_) => (&self.film, (4, 2)),
            None => (&self.screen, (1, 1)),
        };
        let bind_group = self.bind(pipeline, &desk, shot);
        let mut encoder = self.device.create_command_encoder(&Default::default());
        desk.load(&mut encoder);
        {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &bind_group, &[]);
            // Groups of 8 by 8 blocks, as in the program.
            pass.dispatch_workgroups(
                width.div_ceil(block.0 * 8) as u32,
                height.div_ceil(block.1 * 8) as u32,
                1,
            );
        }
        encoder.copy_buffer_to_buffer(&desk.output, 0, &desk.outbox, 0, desk.made_for.output);
        self.queue.submit([encoder.finish()]);
        let done = open(&desk.outbox, wgpu::MapMode::Read);
        // Lets the chip begin, without waiting for it.
        self.device.poll(wgpu::PollType::Poll)?;
        Ok(Pending {
            desk,
            done,
            width,
            height,
            film,
        })
    }

    /// Waits for a picture and lets `read` have its bytes.
    fn read<T>(
        &mut self,
        Pending { desk, done, .. }: Pending,
        read: impl FnOnce(&[u8]) -> T,
    ) -> anyhow::Result<T> {
        self.wait(&done)?;
        let value = read(&desk.outbox.get_mapped_range(..)?);
        desk.outbox.unmap();
        // Nothing uses the inbox any more, so this is quick.
        self.wait(&open(&desk.inbox, wgpu::MapMode::Write))?;
        self.desks.push(desk);
        Ok(value)
    }

    fn wait(&self, mapped: &Mapped) -> anyhow::Result<()> {
        loop {
            match mapped.try_recv() {
                Ok(result) => return Ok(result?),
                Err(flume::TryRecvError::Disconnected) => anyhow::bail!("the graphics chip failed"),
                Err(flume::TryRecvError::Empty) => {
                    self.device.poll(wgpu::PollType::wait_indefinitely())?;
                }
            }
        }
    }

    fn bind(&self, pipeline: &wgpu::ComputePipeline, desk: &Desk, shot: &Shot) -> wgpu::BindGroup {
        let view =
            |i: usize| desk.planes[i.min(desk.planes.len() - 1)].create_view(&Default::default());
        let views = [view(0), view(1), view(2)];
        let lut = match (&shot.grade, &self.lut) {
            (Some(_), Some((_, values))) => values,
            _ => &self.nothing,
        };
        let entry = |binding, resource| wgpu::BindGroupEntry { binding, resource };
        let texture = |i: usize| wgpu::BindingResource::TextureView(&views[i]);
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                entry(0, desk.numbers.as_entire_binding()),
                entry(1, texture(0)),
                entry(2, texture(1)),
                entry(3, texture(2)),
                entry(4, lut.as_entire_binding()),
                entry(5, desk.output.as_entire_binding()),
            ],
        })
    }
}

impl Desk {
    fn new(device: &wgpu::Device, made_for: Sizes) -> Self {
        use wgpu::BufferUsages as Usage;
        let buffer = |label, size, usage, mapped_at_creation| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size,
                usage,
                mapped_at_creation,
            })
        };
        let texture = |plane: &PlaneSize| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some("plane"),
                size: plane.extent(),
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: plane.format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
                texture_binding_view_dimension: None,
            })
        };
        let inbox = made_for.planes.iter().map(PlaneSize::bytes).sum();
        let (copy_to, copy_from) = (Usage::COPY_DST, Usage::COPY_SRC);
        Self {
            numbers: buffer("numbers", WORDS as u64 * 4, Usage::UNIFORM | copy_to, false),
            inbox: buffer("inbox", inbox, Usage::MAP_WRITE | copy_from, true),
            planes: made_for.planes.iter().map(texture).collect(),
            output: buffer("output", made_for.output, Usage::STORAGE | copy_from, false),
            outbox: buffer("outbox", made_for.output, Usage::MAP_READ | copy_to, false),
            made_for,
        }
    }

    /// Copies a frame into the inbox and closes it.
    fn put(&self, frame: &Video) -> anyhow::Result<()> {
        {
            let mut inbox = self.inbox.get_mapped_range_mut(..)?;
            for (i, plane) in self.made_for.planes.iter().enumerate() {
                let (data, stride) = (frame.data(i), frame.stride(i));
                let rows = plane.height as usize;
                ensure!(
                    plane.width >= 2
                        && rows >= 2
                        && stride >= plane.row
                        && data.len() >= stride * (rows - 1) + plane.row,
                    "the picture is damaged or too small"
                );
                let start = plane.offset as usize;
                if stride == plane.stride && data.len() >= stride * rows {
                    let size = stride * rows;
                    inbox
                        .slice(start..start + size)
                        .copy_from_slice(&data[..size]);
                    continue;
                }
                for y in 0..rows {
                    let to = start + y * plane.stride;
                    inbox
                        .slice(to..to + plane.row)
                        .copy_from_slice(&data[y * stride..][..plane.row])
                }
            }
        }
        self.inbox.unmap();
        Ok(())
    }

    /// Moves the frame from the inbox to the planes.
    fn load(&self, encoder: &mut wgpu::CommandEncoder) {
        for (texture, plane) in self.planes.iter().zip(&self.made_for.planes) {
            encoder.copy_buffer_to_texture(
                wgpu::TexelCopyBufferInfo {
                    buffer: &self.inbox,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: plane.offset,
                        bytes_per_row: Some(plane.stride as u32),
                        rows_per_image: None,
                    },
                },
                texture.as_image_copy(),
                plane.extent(),
            )
        }
    }
}

impl PlaneSize {
    fn extent(&self) -> wgpu::Extent3d {
        wgpu::Extent3d {
            width: self.width,
            height: self.height,
            depth_or_array_layers: 1,
        }
    }
    fn bytes(&self) -> u64 {
        self.stride as u64 * self.height as u64
    }
}

/// Asks for access to a buffer. The answer comes while the device is polled.
fn open(buffer: &wgpu::Buffer, mode: wgpu::MapMode) -> Mapped {
    let (done, mapped) = flume::bounded(1);
    buffer.map_async(mode, .., move |result| {
        // Nobody waits any more if the picture was given up.
        done.send(result).ok();
    });
    mapped
}

/// The length of `Shot` in `chip.wgsl`, in words.
const WORDS: usize = 24;

/// The length of a row of film in words. Four pixels are written at a time.
fn film_row(width: usize, deep: bool) -> u32 {
    width.div_ceil(4) as u32 * if deep { 2 } else { 1 }
}

fn lut_buffer(device: &wgpu::Device, queue: &wgpu::Queue, values: &[[f32; 4]]) -> wgpu::Buffer {
    let bytes: Vec<u8> = values
        .iter()
        .flatten()
        .flat_map(|v| v.to_le_bytes())
        .collect();
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("LUT"),
        size: bytes.len() as u64,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    queue.write_buffer(&buffer, 0, &bytes);
    buffer
}

/// How a frame lies in memory.
struct Stored {
    light: wgpu::TextureFormat,
    colour: wgpu::TextureFormat,
    /// The two colour values are in planes of their own.
    split: bool,
    /// Turns a stored number into its 10-bit value.
    ten_bits: f32,
}

impl Stored {
    /// The planes of a frame, as they follow each other in the inbox.
    fn planes(&self, width: u32, height: u32) -> Vec<PlaneSize> {
        let half = (width.div_ceil(2), height.div_ceil(2));
        let mut sizes = vec![(width, height, self.light)];
        for _ in 0..if self.split { 2 } else { 1 } {
            sizes.push((half.0, half.1, self.colour))
        }
        let mut offset = 0;
        sizes
            .into_iter()
            .map(|(width, height, format)| {
                let row = width as usize * format.block_copy_size(None).unwrap_or(1) as usize;
                let plane = PlaneSize {
                    width,
                    height,
                    format,
                    offset,
                    row,
                    stride: row.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as usize),
                };
                offset += plane.bytes();
                plane
            })
            .collect()
    }

    fn of(format: Pixel) -> anyhow::Result<Self> {
        use wgpu::TextureFormat::{R8Uint, R16Uint, Rg8Uint, Rg16Uint};
        let (light, colour, split, ten_bits) = match format {
            Pixel::P010LE => (R16Uint, Rg16Uint, false, 1. / 64.),
            Pixel::NV12 => (R8Uint, Rg8Uint, false, 4.),
            Pixel::YUV420P10LE => (R16Uint, R16Uint, true, 1.),
            Pixel::YUV420P | Pixel::YUVJ420P => (R8Uint, R8Uint, true, 4.),
            other => anyhow::bail!("unsupported pixel format {other:?}"),
        };
        Ok(Self {
            light,
            colour,
            split,
            ten_bits,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        framing::{Lens, Rect},
        render::{draw, preview, test_frame, test_lut},
    };

    const FORMATS: [Pixel; 4] = [
        Pixel::P010LE,
        Pixel::NV12,
        Pixel::YUV420P10LE,
        Pixel::YUV420P,
    ];

    /// Every way to draw a frame of 256 by 128: plain, straightened, graded, and both.
    fn shots(turns: u8) -> Vec<Shot> {
        let (w, h) = if turns % 2 == 1 {
            (128., 256.)
        } else {
            (256., 128.)
        };
        let lut = Arc::new(test_lut());
        [
            (None, None),
            (Lens::new(0.3, w, h), None),
            (None, Some((lut.clone(), 0.7))),
            (Lens::new(-0.2, w, h), Some((lut, 1.))),
        ]
        .into_iter()
        .map(|(lens, grade)| Shot {
            crop: Rect {
                x: 20.,
                y: 30.,
                w: 80.,
                h: 60.,
            },
            lens,
            grade,
            // Not a multiple of four, which is how many pixels are drawn at a time.
            width: 90,
            height: 66,
        })
        .collect()
    }

    /// Includes drivers that run on the processor, as in a container.
    fn chip() -> Option<Chip> {
        Chip::any()
            .inspect_err(|error| eprintln!("not tested: {error}"))
            .ok()
            .map(|(chip, _)| chip)
    }

    #[test]
    fn the_screen_shows_the_same_picture_as_with_the_processor() {
        let Some(mut chip) = chip() else { return };
        for format in FORMATS {
            let frame = test_frame(format);
            for turns in 0..4 {
                for (i, shot) in shots(turns).iter().enumerate() {
                    let there = chip.draw(&frame, turns, shot).unwrap();
                    let here = preview(&frame, turns, shot).unwrap();
                    assert_eq!(there.data.len(), here.data.len());
                    for (at, (a, b)) in there.data.iter().zip(&here.data).enumerate() {
                        assert!(
                            a.abs_diff(*b) <= 2,
                            "{a} instead of {b} at {at}, {format:?}, {turns} turns, shot {i}"
                        )
                    }
                }
            }
        }
    }

    #[test]
    fn exported_pictures_are_the_same_as_with_the_processor() {
        let Some(mut chip) = chip() else { return };
        for format in FORMATS {
            let frame = test_frame(format);
            for (turns, deep) in [(0, true), (1, true), (2, false), (3, false)] {
                for (i, shot) in shots(turns).iter().enumerate() {
                    let pending = chip.start_film(&frame, turns, shot, deep).unwrap();
                    let there = chip.finish_film(pending).unwrap();
                    let here = draw(&frame, turns, shot, deep).unwrap();
                    for (plane, height) in [(0, 66), (1, 33)] {
                        for at in 0..90 * height {
                            let value = |f: &Video| {
                                let row = &f.data(plane)[at / 90 * f.stride(plane)..];
                                let x = at % 90;
                                if deep {
                                    u16::from_le_bytes([row[x * 2], row[x * 2 + 1]]) >> 6
                                } else {
                                    row[x] as u16
                                }
                            };
                            let (a, b) = (value(&there), value(&here));
                            assert!(
                                a.abs_diff(b) <= 2,
                                "{a} instead of {b} at {at} of plane {plane}, {format:?}, {turns} turns, shot {i}"
                            )
                        }
                    }
                }
            }
        }
    }
}
