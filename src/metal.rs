//! Draws frames on the graphics chip of a Mac, where they were decoded, for the screen and for export.
//!
//! A 4K frame is never copied to ordinary memory this way, so the work does not depend on how busy the processor is.
//! The pictures are the same as those that `render::preview` and `render::draw` make on the processor.

use crate::{
    chip::Drawing,
    lut::Lut,
    render::{Geometry, Shot},
};
use anyhow::{Context, ensure};
use ffmpeg_next::{format::Pixel, frame::Video};
use objc2::{rc::Retained, runtime::ProtocolObject};
use objc2_core_foundation::{CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferGetHeightOfPlane, CVPixelBufferGetIOSurface,
    CVPixelBufferGetPixelFormatType, CVPixelBufferGetWidthOfPlane, CVPixelBufferPool,
    kCVPixelBufferHeightKey, kCVPixelBufferIOSurfacePropertiesKey,
    kCVPixelBufferPixelFormatTypeKey, kCVPixelBufferWidthKey,
    kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
    kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
    kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange,
};
use objc2_foundation::NSString;
use objc2_metal::{
    MTLBuffer, MTLCommandBuffer, MTLCommandBufferStatus, MTLCommandEncoder, MTLCommandQueue,
    MTLComputeCommandEncoder, MTLComputePipelineState, MTLCreateSystemDefaultDevice, MTLDevice,
    MTLLibrary, MTLPixelFormat, MTLResourceOptions, MTLSize, MTLTexture, MTLTextureDescriptor,
    MTLTextureUsage,
};
use std::{
    ptr::{self, NonNull},
    sync::Arc,
};

/// A finished picture in graphics memory.
#[derive(Clone)]
pub struct Surface(pub CFRetained<CVPixelBuffer>);
// SAFETY: CoreVideo buffers may be retained and released on any thread, and nobody writes to a finished picture.
unsafe impl Send for Surface {}

/// The numbers that `metal.metal` needs. The layout must match `Shot` there.
#[repr(C)]
struct Numbers {
    geometry: Geometry,
    /// `ten_bits` for the picture that is drawn.
    ten_bits_out: f32,
    /// Metal rounds the size of a structure up.
    _unused: f32,
}

type Pipeline = Retained<ProtocolObject<dyn MTLComputePipelineState>>;
type Buffer = Retained<ProtocolObject<dyn MTLBuffer>>;
type Texture = Retained<ProtocolObject<dyn MTLTexture>>;

pub struct Metal {
    device: Retained<ProtocolObject<dyn MTLDevice>>,
    queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    screen: Pipeline,
    film: Pipeline,
    /// Memory for pictures of one size, used again and again.
    pool: Option<(usize, usize, CFRetained<CVPixelBufferPool>)>,
    lut: Option<(Arc<Lut>, Buffer)>,
    /// Stands in for the LUT when there is none.
    nothing: Buffer,
}
// SAFETY: Metal and CoreVideo objects are not tied to a thread, and `draw` needs the only reference to a `Metal`.
unsafe impl Send for Metal {}

impl Metal {
    pub fn new() -> anyhow::Result<Self> {
        ensure!(Drawing::Metal.is_allowed(), "it was turned off");
        let device = MTLCreateSystemDefaultDevice().context("there is no graphics chip")?;
        let library = device
            .newLibraryWithSource_options_error(
                &NSString::from_str(include_str!("metal.metal")),
                None,
            )
            .map_err(|error| anyhow::anyhow!("{}", error.localizedDescription()))?;
        let pipeline = |name| -> anyhow::Result<Pipeline> {
            let function = library
                .newFunctionWithName(&NSString::from_str(name))
                .with_context(|| format!("the drawing program has no {name}"))?;
            device
                .newComputePipelineStateWithFunction_error(&function)
                .map_err(|error| anyhow::anyhow!("{}", error.localizedDescription()))
        };
        Ok(Self {
            queue: device.newCommandQueue().context("no command queue")?,
            nothing: buffer(&device, &[[0f32; 4]])?,
            screen: pipeline("draw_for_screen")?,
            film: pipeline("draw_for_film")?,
            device,
            pool: None,
            lut: None,
        })
    }

    /// Draws a frame that FFmpeg left on the graphics chip, for the screen.
    pub fn draw(&mut self, frame: &Video, turns: u8, shot: &Shot) -> anyhow::Result<Surface> {
        let size = (frame.width() as usize, frame.height() as usize);
        self.draw_buffer(stored(frame)?, size, turns, shot)
    }

    /// Draws such a frame into another one, in the format of films. The size in `shot` must be that of `out`.
    pub fn draw_film(
        &mut self,
        frame: &Video,
        turns: u8,
        shot: &Shot,
        out: &mut Video,
    ) -> anyhow::Result<()> {
        ensure!(
            (shot.width, shot.height) == (out.width() as usize, out.height() as usize),
            "the picture has the wrong size"
        );
        let size = (frame.width() as usize, frame.height() as usize);
        self.run(stored(frame)?, size, turns, shot, stored(out)?, true)
    }

    fn draw_buffer(
        &mut self,
        stored: &CVPixelBuffer,
        size: (usize, usize),
        turns: u8,
        shot: &Shot,
    ) -> anyhow::Result<Surface> {
        // Colour is stored once for every two by two pixels.
        let shot = Shot {
            width: shot.width.max(2) & !1,
            height: shot.height.max(2) & !1,
            ..shot.clone()
        };
        let picture = self.empty_picture(shot.width, shot.height)?;
        self.run(stored, size, turns, &shot, &picture, false)?;
        Ok(Surface(picture))
    }

    /// `film`: draw for an encoder, otherwise for the screen.
    fn run(
        &mut self,
        stored: &CVPixelBuffer,
        (width, height): (usize, usize),
        turns: u8,
        shot: &Shot,
        picture: &CVPixelBuffer,
        film: bool,
    ) -> anyhow::Result<()> {
        let (light, colour, ten_bits) = formats(stored)?;
        let (light_out, colour_out, ten_bits_out) = formats(picture)?;
        let (w, h) = (shot.width, shot.height);
        let read = MTLTextureUsage::ShaderRead;
        let write = MTLTextureUsage::ShaderWrite;
        let textures = [
            self.texture(stored, 0, light, read)?,
            self.texture(stored, 1, colour, read)?,
            self.texture(picture, 0, light_out, write)?,
            self.texture(picture, 1, colour_out, write)?,
        ];
        if let Some((lut, _)) = &shot.grade
            && !self.lut.as_ref().is_some_and(|(l, _)| Arc::ptr_eq(l, lut))
        {
            self.lut = Some((lut.clone(), buffer(&self.device, lut.values())?))
        }
        let numbers = Numbers {
            geometry: Geometry::new((width, height), turns, shot, ten_bits),
            ten_bits_out,
            _unused: 0.,
        };
        let values = match (&shot.grade, &self.lut) {
            (Some(_), Some((_, values))) => values,
            _ => &self.nothing,
        };

        let commands = self.queue.commandBuffer().context("no command buffer")?;
        let encoder = commands.computeCommandEncoder().context("no encoder")?;
        encoder.setComputePipelineState(if film { &self.film } else { &self.screen });
        // SAFETY: the places and types match the arguments of the programs in `metal.metal`, whose `Shot` has the layout of
        // `Numbers`. Everything stays alive until the commands are done, at the end of this function.
        unsafe {
            for (i, texture) in textures.iter().enumerate() {
                encoder.setTexture_atIndex(Some(texture), i)
            }
            encoder.setBytes_length_atIndex(
                NonNull::from(&numbers).cast(),
                size_of::<Numbers>(),
                0,
            );
            encoder.setBuffer_offset_atIndex(Some(values), 0, 1);
        }
        let size = |width, height| MTLSize {
            width,
            height,
            depth: 1,
        };
        encoder.dispatchThreads_threadsPerThreadgroup(size(w / 2, h / 2), size(8, 8));
        encoder.endEncoding();
        commands.commit();
        commands.waitUntilCompleted();
        ensure!(
            commands.status() == MTLCommandBufferStatus::Completed,
            "the graphics chip could not draw the picture"
        );
        Ok(())
    }

    /// Memory for a picture, in the one format that GPUI shows.
    fn empty_picture(
        &mut self,
        width: usize,
        height: usize,
    ) -> anyhow::Result<CFRetained<CVPixelBuffer>> {
        if !matches!(&self.pool, Some((w, h, _)) if (*w, *h) == (width, height)) {
            self.pool = Some((width, height, pool(width, height)?))
        }
        let (_, _, pool) = self.pool.as_ref().context("no memory for pictures")?;
        let mut made = ptr::null_mut();
        // SAFETY: `made` may be written to.
        let code =
            unsafe { CVPixelBufferPool::create_pixel_buffer(None, pool, NonNull::from(&mut made)) };
        let made =
            NonNull::new(made).with_context(|| format!("no memory for a picture: {code}"))?;
        // SAFETY: the call above gave us this reference.
        Ok(unsafe { CFRetained::from_raw(made) })
    }

    /// One plane of a buffer, without copying it. The buffer must outlive the use of the texture.
    fn texture(
        &self,
        buffer: &CVPixelBuffer,
        plane: usize,
        format: MTLPixelFormat,
        usage: MTLTextureUsage,
    ) -> anyhow::Result<Texture> {
        let surface =
            CVPixelBufferGetIOSurface(Some(buffer)).context("the frame cannot be shared")?;
        // SAFETY: the size is that of the plane.
        let descriptor = unsafe {
            MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                format,
                CVPixelBufferGetWidthOfPlane(buffer, plane),
                CVPixelBufferGetHeightOfPlane(buffer, plane),
                false,
            )
        };
        descriptor.setUsage(usage);
        self.device
            .newTextureWithDescriptor_iosurface_plane(&descriptor, &surface, plane)
            .context("the graphics chip cannot read the frame")
    }
}

/// The buffer in which FFmpeg keeps a frame on the graphics chip.
fn stored(frame: &Video) -> anyhow::Result<&CVPixelBuffer> {
    ensure!(
        frame.format() == Pixel::VIDEOTOOLBOX,
        "the frame is not on the graphics chip"
    );
    // SAFETY: a frame of this format keeps its CVPixelBuffer in the fourth place, for as long as it exists.
    unsafe { (*frame.as_ptr()).data[3].cast::<CVPixelBuffer>().as_ref() }
        .context("the frame is empty")
}

/// How to read or write the brightness and the colours of a buffer, and what turns a sample into its 10-bit value.
fn formats(buffer: &CVPixelBuffer) -> anyhow::Result<(MTLPixelFormat, MTLPixelFormat, f32)> {
    #[allow(non_upper_case_globals)]
    match CVPixelBufferGetPixelFormatType(buffer) {
        // The 10 bits are at the top of 16.
        kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange => Ok((
            MTLPixelFormat::R16Unorm,
            MTLPixelFormat::RG16Unorm,
            65535. / 64.,
        )),
        kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
        | kCVPixelFormatType_420YpCbCr8BiPlanarFullRange => {
            Ok((MTLPixelFormat::R8Unorm, MTLPixelFormat::RG8Unorm, 255. * 4.))
        }
        other => anyhow::bail!("unsupported pixel format {other:#x}"),
    }
}

fn buffer(device: &ProtocolObject<dyn MTLDevice>, values: &[[f32; 4]]) -> anyhow::Result<Buffer> {
    // SAFETY: the pointer and the length describe `values`, which are copied.
    unsafe {
        device.newBufferWithBytes_length_options(
            NonNull::from(values).cast(),
            size_of_val(values),
            MTLResourceOptions::StorageModeShared,
        )
    }
    .context("no graphics memory")
}

fn pool(width: usize, height: usize) -> anyhow::Result<CFRetained<CVPixelBufferPool>> {
    let number = |n: i64| CFNumber::new_i64(n);
    let (format, width, height) = (
        number(kCVPixelFormatType_420YpCbCr8BiPlanarFullRange.into()),
        number(width as i64),
        number(height as i64),
    );
    let shared = CFDictionary::<CFString, CFType>::empty();
    // SAFETY: these are constants of CoreVideo.
    let keys = unsafe {
        [
            kCVPixelBufferPixelFormatTypeKey,
            kCVPixelBufferWidthKey,
            kCVPixelBufferHeightKey,
            kCVPixelBufferIOSurfacePropertiesKey,
        ]
    };
    let wanted = CFDictionary::<CFString, CFType>::from_slices(
        &keys,
        &[&format, &width, &height, shared.as_opaque()],
    );
    let mut made = ptr::null_mut();
    // SAFETY: the keys have values of the types that CoreVideo asks for, and `made` may be written to.
    let code = unsafe {
        CVPixelBufferPool::create(
            None,
            None,
            Some(wanted.as_opaque()),
            NonNull::from(&mut made),
        )
    };
    let made = NonNull::new(made).with_context(|| format!("no memory for pictures: {code}"))?;
    // SAFETY: the call above gave us this reference.
    Ok(unsafe { CFRetained::from_raw(made) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        frames::Frames,
        framing::{Lens, Rect},
        render::{draw, preview, test_frame, test_lut},
        source::download,
    };
    use objc2_core_video::{
        CVPixelBufferCreate, CVPixelBufferGetBaseAddressOfPlane,
        CVPixelBufferGetBytesPerRowOfPlane, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags,
        CVPixelBufferUnlockBaseAddress,
    };

    const SIZE: (usize, usize) = (256, 128);
    const CROP: Rect = Rect {
        x: 20.,
        y: 30.,
        w: 80.,
        h: 60.,
    };

    /// Runs `with` on the rows of a plane.
    fn with_plane(buffer: &CVPixelBuffer, plane: usize, with: impl FnOnce(&mut [u8], usize)) {
        let flags = CVPixelBufferLockFlags(0);
        // SAFETY: the memory of the plane is valid while it is locked, and nothing else uses it.
        unsafe {
            assert_eq!(CVPixelBufferLockBaseAddress(buffer, flags), 0);
            let stride = CVPixelBufferGetBytesPerRowOfPlane(buffer, plane);
            let start = CVPixelBufferGetBaseAddressOfPlane(buffer, plane).cast::<u8>();
            let size = stride * CVPixelBufferGetHeightOfPlane(buffer, plane);
            with(std::slice::from_raw_parts_mut(start, size), stride);
            assert_eq!(CVPixelBufferUnlockBaseAddress(buffer, flags), 0);
        }
    }

    fn upload(frame: &Video) -> CFRetained<CVPixelBuffer> {
        let shared = CFDictionary::<CFString, CFType>::empty();
        // SAFETY: a constant of CoreVideo.
        let key = unsafe { kCVPixelBufferIOSurfacePropertiesKey };
        let wanted = CFDictionary::<CFString, CFType>::from_slices(&[key], &[shared.as_opaque()]);
        let mut made = ptr::null_mut();
        // SAFETY: the dictionary has the expected types, and `made` may be written to and is then ours.
        let buffer = unsafe {
            CVPixelBufferCreate(
                None,
                SIZE.0,
                SIZE.1,
                kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange,
                Some(wanted.as_opaque()),
                NonNull::from(&mut made),
            );
            CFRetained::from_raw(NonNull::new(made).unwrap())
        };
        for plane in 0..2 {
            with_plane(&buffer, plane, |rows, stride| {
                let from = frame.data(plane).chunks(frame.stride(plane));
                for (to, from) in rows.chunks_mut(stride).zip(from) {
                    to[..SIZE.0 * 2].copy_from_slice(&from[..SIZE.0 * 2])
                }
            })
        }
        buffer
    }

    /// Red, green and blue of a pixel, turned from YUV the way GPUI does it.
    fn shown(picture: &Surface, x: usize, y: usize) -> [f32; 3] {
        let (mut light, mut colour) = (0., [0.; 2]);
        with_plane(&picture.0, 0, |rows, stride| {
            light = rows[y * stride + x] as f32
        });
        with_plane(&picture.0, 1, |rows, stride| {
            let at = y / 2 * stride + x / 2 * 2;
            colour = [rows[at] as f32 - 127.5, rows[at + 1] as f32 - 127.5]
        });
        [
            light + 1.402 * colour[1],
            light - 0.3441 * colour[0] - 0.7141 * colour[1],
            light + 1.772 * colour[0],
        ]
    }

    #[test]
    fn the_graphics_chip_draws_the_same_picture_as_the_processor() {
        let Ok(mut metal) = Metal::new() else {
            eprintln!("not tested: there is no graphics chip");
            return;
        };
        let frame = test_frame(Pixel::P010LE);
        let (stored, lut) = (upload(&frame), Arc::new(test_lut()));
        for turns in 0..4 {
            let (w, h) = if turns % 2 == 1 {
                (128., 256.)
            } else {
                (256., 128.)
            };
            for (lens, grade) in [
                (None, None),
                (Lens::new(0.3, w, h), None),
                (None, Some((lut.clone(), 0.7))),
                (Lens::new(-0.2, w, h), Some((lut.clone(), 1.))),
            ] {
                let shot = Shot {
                    crop: CROP,
                    lens,
                    grade,
                    width: 80,
                    height: 60,
                };
                let there = metal.draw_buffer(&stored, SIZE, turns, &shot).unwrap();
                let here = preview(&frame, turns, &shot).unwrap();
                for (x, y) in [(0, 0), (79, 59), (33, 12), (8, 51), (60, 30)] {
                    let p = &here.data[(y * 80 + x) * 4..][..3];
                    let difference = shown(&there, x, y)
                        .iter()
                        .zip([p[2], p[1], p[0]])
                        .map(|(a, b)| (a.clamp(0., 255.) - b as f32).abs())
                        .fold(0., f32::max);
                    assert!(
                        difference < 8.,
                        "{difference} at {x} {y}, {turns} turns, lens {}, LUT {}",
                        shot.lens.is_some(),
                        shot.grade.is_some()
                    )
                }
            }
        }
    }

    #[test]
    fn exported_pictures_are_the_same_as_those_of_the_processor() {
        let Ok(mut metal) = Metal::new() else {
            eprintln!("not tested: there is no graphics chip");
            return;
        };
        let frame = test_frame(Pixel::P010LE);
        let there = Frames::new(SIZE.0, SIZE.1, Pixel::P010LE)
            .unwrap()
            .upload(&frame)
            .unwrap();
        let lut = Arc::new(test_lut());
        for (turns, deep) in [(0, true), (1, true), (2, false), (3, true)] {
            let format = if deep { Pixel::P010LE } else { Pixel::NV12 };
            let frames = Frames::new(80, 60, format).unwrap();
            for (lens, grade) in [
                (None, None),
                (Lens::new(0.3, 128., 256.), None),
                (None, Some((lut.clone(), 0.7))),
            ] {
                let shot = Shot {
                    crop: CROP,
                    lens,
                    grade,
                    width: 80,
                    height: 60,
                };
                let mut out = frames.empty().unwrap();
                metal.draw_film(&there, turns, &shot, &mut out).unwrap();
                let out = download(&out).unwrap().unwrap();
                let here = draw(&frame, turns, &shot, deep).unwrap();
                for (plane, height) in [(0, 60), (1, 30)] {
                    for y in 0..height {
                        for x in 0..80 {
                            let value = |f: &Video| {
                                let row = &f.data(plane)[y * f.stride(plane)..];
                                if deep {
                                    (u16::from_le_bytes([row[x * 2], row[x * 2 + 1]]) >> 6) as i32
                                } else {
                                    row[x] as i32 * 4
                                }
                            };
                            let (a, b) = (value(&out), value(&here));
                            assert!(
                                (a - b).abs() <= 4,
                                "{a} instead of {b} at {x} {y} of plane {plane}, {turns} turns, lens {}, LUT {}",
                                shot.lens.is_some(),
                                shot.grade.is_some()
                            )
                        }
                    }
                }
            }
        }
    }
}
