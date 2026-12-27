//! Draws frames (crop, straighten, scale, grade, skeleton) and exports them.
//!
//! An exported picture stays in 10-bit YUV from start to finish and is only turned into RGB when there is a LUT.

use crate::{
    analysis::Control,
    chip::{Chip, Pending},
    convert::{Bgra, Region, convert},
    frames::{self, Frames},
    framing::{CropPath, Lens, Quality, Rect, Sample, Settings},
    lut::Lut,
    project::Codec,
    skeleton::{Mark, Skeleton},
    sound::Sound,
    source::{Source, download},
    timing::{Rate, Slow, TimeMap},
};
use ffmpeg_next::{self as ff, Rational, codec, format::Pixel, frame::Video};
use rayon::prelude::*;
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, atomic::Ordering::Relaxed},
    time::Instant,
};

/// Everything one export needs, fixed at the moment it was queued.
#[derive(Clone)]
pub struct Request {
    pub clip: PathBuf,
    pub output: PathBuf,
    pub start: f64,
    pub end: f64,
    pub samples: Vec<Sample>,
    pub framing: Settings,
    pub quality: Quality,
    pub codec: Codec,
    pub rate: Rate,
    pub slow: Vec<Slow>,
    pub slowdown: f64,
    pub skeleton: bool,
    pub lut: Option<Arc<Lut>>,
    pub lut_intensity: f64,
    /// None picks the first encoder that works on this computer.
    pub encoder: Option<String>,
}

#[derive(Debug)]
pub struct Report {
    pub encoder: String,
    pub frames: usize,
    pub width: usize,
    pub height: usize,
    pub render_ms: f32,
}

/// The export was stopped on request.
#[derive(Debug)]
pub struct Stopped;
impl std::fmt::Display for Stopped {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "stopped")
    }
}
impl std::error::Error for Stopped {}

/// Hardware encoders first, the processor last.
const HEVC: [&str; 5] = [
    "hevc_videotoolbox",
    "hevc_nvenc",
    "hevc_amf",
    "hevc_qsv",
    "libx265",
];
const H264: [&str; 5] = [
    "h264_videotoolbox",
    "h264_nvenc",
    "h264_amf",
    "h264_qsv",
    "libx264",
];

/// Writes next to the output and puts the file in place once it is complete, so a file that is already there survives
/// a failed or stopped export.
pub fn export(request: &Request, control: &Control) -> anyhow::Result<Report> {
    let name = request
        .output
        .file_name()
        .ok_or_else(|| anyhow::anyhow!("the output has no file name"))?
        .to_string_lossy();
    let part = request.output.with_file_name(format!(".part-{name}"));
    let result = write(request, &part, control).and_then(|report| {
        std::fs::rename(&part, &request.output)?;
        Ok(report)
    });
    if result.is_err() {
        // There may be no file yet, and the first error is the one to report.
        std::fs::remove_file(&part).ok();
    }
    result
}

/// Bits a second that keep the picture clean. Small pictures need more per pixel, and H.264 more than HEVC.
fn bitrate(width: usize, height: usize, fps: f64, codec: Codec) -> usize {
    let pixels = (width * height) as f64;
    let per_pixel =
        0.0863 * (2880. * 1620. / pixels).powf(0.25) * if codec == Codec::H264 { 1.5 } else { 1. };
    (per_pixel * pixels * fps.max(30.)) as usize
}

fn write(r: &Request, file: &Path, control: &Control) -> anyhow::Result<Report> {
    let mut source = Source::open(&r.clip, false, false)?;
    let info = source.info.clone();
    let picture = (info.width as f64, info.height as f64);
    let (width, height) = CropPath::output_size(picture.0, picture.1, r.framing.aspect, r.quality);
    let path = CropPath::new(
        &r.samples,
        picture.0,
        picture.1,
        info.fps,
        info.duration,
        &r.framing,
    );
    let skeleton = if r.skeleton && Skeleton::is_usable(&r.samples) {
        Skeleton::new(&r.samples)
    } else {
        Skeleton::default()
    };
    let map = TimeMap::new(r.start, r.end.min(info.duration), &r.slow, r.slowdown);
    let rate = r.rate.of(info.rate);
    // As filmed, every frame keeps its own time. Otherwise the output has even steps.
    let as_filmed = r.rate == Rate::Source && !map.has_slow_parts();
    let base = if as_filmed {
        source.time_base
    } else {
        rate.invert()
    };
    let expected = ((map.duration * f64::from(rate)).round() as usize).max(1);
    source.seek(r.start)?;

    let mut output = ff::format::output(file)?;
    let deep = r.codec == Codec::Hevc;
    let global = output
        .format()
        .flags()
        .contains(ff::format::Flags::GLOBAL_HEADER);
    let mut artist = Artist::new(&mut source, (width, height), deep);
    let (mut encoder, name) = open_encoder(r, (width, height), rate, base, global, &artist)?;
    artist.draws_for(&name);
    {
        let mut stream = output.add_stream(encoder.codec())?;
        stream.set_parameters(&encoder);
        stream.set_time_base(base);
        stream.set_avg_frame_rate(rate);
        // QuickTime only plays HEVC under this tag.
        if deep {
            // SAFETY: `stream` was just added to `output`, which gives every stream its parameters.
            unsafe { (*(*stream.as_mut_ptr()).codecpar).codec_tag = u32::from_le_bytes(*b"hvc1") }
        }
    }
    let mut sound = Sound::open(&r.clip, &map, true, &mut output)?;
    output.write_header()?;
    let out_base = output.stream(0).expect("just added").time_base();

    let (decoded, to_render) = flume::bounded::<(Video, f64)>(4);
    let (rendered, to_encode) = flume::bounded::<Video>(4);
    let half = 0.5 / info.fps;
    let (start, end) = (r.start, r.start.max(r.end.min(info.duration)));
    std::thread::scope(|scope| -> anyhow::Result<Report> {
        let decoding = scope.spawn(move || -> anyhow::Result<()> {
            while let Some((frame, time)) = source.next(start - half)? {
                if time >= end - half || decoded.send((frame, time)).is_err() {
                    break;
                }
            }
            Ok(())
        });
        let map = &map;
        let rendering = scope.spawn(move || -> anyhow::Result<f32> {
            let (mut spent, mut count) = (0., 0);
            let mut jobs = VecDeque::new();
            let mut render = |frame: &Rc<Video>, time: f64, pts: i64| -> anyhow::Result<bool> {
                let began = Instant::now();
                let crop = path.at(time);
                let grade = r.lut.clone().map(|l| (l, r.lut_intensity as f32));
                let shot = Shot {
                    crop,
                    lens: path.lens,
                    grade,
                    width,
                    height,
                };
                let size = (width as f64, height as f64);
                let marks = skeleton.marks(time, crop, picture, size, path.lens);
                jobs.push_back(artist.start(frame.clone(), shot, marks, pts)?);
                let drawn = match jobs.len() {
                    AT_ONCE.. => jobs.pop_front().map(|job| artist.finish(job)).transpose()?,
                    _ => None,
                };
                spent += began.elapsed().as_secs_f32() * 1000.;
                count += 1;
                Ok(drawn.is_none_or(|drawn| rendered.send(drawn).is_ok()))
            };
            if as_filmed {
                for (frame, time) in to_render {
                    if !render(
                        &Rc::new(frame),
                        time,
                        ((time - start) / f64::from(base)).round() as i64,
                    )? {
                        break;
                    }
                }
            } else if let Ok((frame, time)) = to_render.recv() {
                let mut current = (Rc::new(frame), time);
                let mut next = to_render.recv().ok();
                for n in 0..expected {
                    let time = map.source(n as f64 / f64::from(rate));
                    while let Some(following) = next.take_if(|f| f.1 <= time + half) {
                        current = (Rc::new(following.0), following.1);
                        next = to_render.recv().ok();
                    }
                    if !render(&current.0, time, n as i64)? {
                        break;
                    }
                }
            }
            let began = Instant::now();
            for job in jobs {
                if rendered.send(artist.finish(job)?).is_err() {
                    break;
                }
            }
            spent += began.elapsed().as_secs_f32() * 1000.;
            Ok(spent / count.max(1) as f32)
        });
        let encoding = (|| -> anyhow::Result<usize> {
            let mut packet = ff::Packet::empty();
            let mut frames = 0;
            let mut drain = |encoder: &mut ff::encoder::Video,
                             output: &mut ff::format::context::Output|
             -> anyhow::Result<()> {
                while encoder.receive_packet(&mut packet).is_ok() {
                    packet.set_stream(0);
                    packet.rescale_ts(base, out_base);
                    packet.write_interleaved(output)?;
                }
                Ok(())
            };
            for drawn in &to_encode {
                if control.stop.load(Relaxed) {
                    return Err(Stopped.into());
                }
                sound.write_until(
                    drawn.pts().unwrap_or(0) as f64 * f64::from(base),
                    &mut output,
                )?;
                encoder.send_frame(&drawn)?;
                frames += 1;
                (control.progress)((frames as f64 / expected as f64).min(0.99));
                drain(&mut encoder, &mut output)?;
            }
            encoder.send_eof()?;
            drain(&mut encoder, &mut output)?;
            sound.write_until(f64::MAX, &mut output)?;
            Ok(frames)
        })();
        // Ends the other threads if encoding failed.
        drop(to_encode);
        let render_ms = rendering.join().expect("rendering does not panic")?;
        decoding.join().expect("decoding does not panic")?;
        let frames = encoding?;
        anyhow::ensure!(frames > 0, "there are no frames in this part of the clip");
        output.write_trailer()?;
        (control.progress)(1.);
        Ok(Report {
            encoder: name,
            frames,
            width,
            height,
            render_ms,
        })
    })
}

fn open_encoder(
    r: &Request,
    (width, height): (usize, usize),
    rate: Rational,
    base: Rational,
    global: bool,
    artist: &Artist,
) -> anyhow::Result<(ff::encoder::Video, String)> {
    let h264 = r.codec == Codec::H264;
    let names: Vec<&str> = match &r.encoder {
        Some(name) => vec![name],
        None => if h264 { H264 } else { HEVC }.to_vec(),
    };
    let mut problems = vec![];
    for name in names {
        let Some(codec) = ff::encoder::find_by_name(name) else {
            continue;
        };
        let mut encoder = codec::context::Context::new_with_codec(codec)
            .encoder()
            .video()?;
        encoder.set_width(width as u32);
        encoder.set_height(height as u32);
        encoder.set_format(match (h264, name.starts_with("libx")) {
            (true, _) => Pixel::NV12,
            (false, false) => Pixel::P010LE,
            (false, true) => Pixel::YUV420P10LE,
        });
        if let Some(frames) = artist.frames_for(name) {
            encoder.set_format(Pixel::VIDEOTOOLBOX);
            frames.attach(&mut encoder)
        }
        encoder.set_time_base(base);
        encoder.set_frame_rate(Some(rate));
        encoder.set_bit_rate(bitrate(width, height, f64::from(rate), r.codec));
        encoder.set_gop(f64::from(rate).round() as u32);
        encoder.set_colorspace(ff::color::Space::BT709);
        encoder.set_color_range(ff::color::Range::MPEG);
        // SAFETY: `encoder` owns the context, and it is not open yet, so its fields may be set.
        unsafe {
            let raw = encoder.as_mut_ptr();
            (*raw).color_primaries = ff::ffi::AVColorPrimaries::AVCOL_PRI_BT709;
            (*raw).color_trc = ff::ffi::AVColorTransferCharacteristic::AVCOL_TRC_BT709;
        }
        if global {
            encoder.set_flags(codec::Flags::GLOBAL_HEADER)
        }
        let mut options = ff::Dictionary::new();
        if !h264 && !name.starts_with("libx") {
            options.set("profile", "main10")
        }
        if name.ends_with("_videotoolbox") {
            // About 1.6 times as fast for HEVC, and measured to look no worse at the same size.
            options.set("prio_speed", "1")
        }
        if name.starts_with("libx") {
            // The processor would take several times as long with the default. The bit rate is high enough for this.
            let preset = if h264 { "superfast" } else { "ultrafast" };
            options.set("preset", preset);
            // Otherwise FFmpeg's library uses a single thread. 0 lets the encoder choose.
            options.set("threads", "0")
        }
        if name == "libx265" {
            options.set("x265-params", "log-level=error")
        }
        match encoder.open_with(options) {
            Ok(opened) => return Ok((opened, name.into())),
            Err(error) => problems.push(format!("{name}: {error}")),
        }
    }
    anyhow::bail!("no video encoder works here ({})", problems.join(", "))
}

/// Pixels are worked out in groups of this many, which the processor can do side by side.
const N: usize = 16;
type Group = [f32; N];

/// How samples are stored: 10 bits at the top or the bottom of two bytes, or one byte. Values are always read as 10 bits.
const HIGH10: u8 = 0;
const LOW10: u8 = 1;
const EIGHT: u8 = 2;

struct Plane<'a> {
    data: &'a [u8],
    stride: usize,
    width: usize,
    height: usize,
}

impl<'a> Plane<'a> {
    /// `lanes` values are stored side by side for each place.
    fn new(
        frame: &'a Video,
        i: usize,
        width: usize,
        height: usize,
        lanes: usize,
        kind: u8,
    ) -> anyhow::Result<Self> {
        let (data, stride) = (frame.data(i), frame.stride(i));
        let row = width * lanes * if kind == EIGHT { 1 } else { 2 };
        // `samples` relies on this.
        anyhow::ensure!(
            width >= 2 && height >= 2 && stride >= row && data.len() >= stride * (height - 1) + row,
            "the picture is damaged or too small"
        );
        Ok(Self {
            data,
            stride,
            width,
            height,
        })
    }

    /// Interpolated values. Whole coordinates are sample centres; places outside get the nearest edge.
    #[inline(always)]
    fn samples<const KIND: u8, const LANES: usize>(
        &self,
        xs: &Group,
        ys: &Group,
    ) -> [Group; LANES] {
        let bytes = if KIND == EIGHT { 1 } else { 2 };
        let (right, top) = ((self.width - 1) as f32, (self.height - 1) as f32);
        let (mut at, mut fx, mut fy) = ([0usize; N], [0f32; N], [0f32; N]);
        for i in 0..N {
            let (x, y) = (xs[i].max(0.).min(right), ys[i].max(0.).min(top));
            let (x0, y0) = (
                (x as u32).min(self.width as u32 - 2),
                (y as u32).min(self.height as u32 - 2),
            );
            (fx[i], fy[i]) = (x - x0 as f32, y - y0 as f32);
            at[i] = y0 as usize * self.stride + x0 as usize * LANES * bytes;
        }
        std::array::from_fn(|lane| {
            let read = |at: usize| {
                // SAFETY: x0 and y0 are at most one less than the last column and row, and `new` checked the size.
                unsafe {
                    if KIND == EIGHT {
                        return (*self.data.get_unchecked(at) as u32 * 4) as f32;
                    }
                    let v = u16::from_le(self.data.as_ptr().add(at).cast::<u16>().read_unaligned());
                    (if KIND == HIGH10 { v >> 6 } else { v }) as f32
                }
            };
            let (mut a, mut b, mut c, mut d) = ([0f32; N], [0f32; N], [0f32; N], [0f32; N]);
            for i in 0..N {
                let o = at[i] + lane * bytes;
                (a[i], b[i], c[i], d[i]) = (
                    read(o),
                    read(o + LANES * bytes),
                    read(o + self.stride),
                    read(o + self.stride + LANES * bytes),
                );
            }
            std::array::from_fn(|i| {
                let (high, low) = (a[i] + (b[i] - a[i]) * fx[i], c[i] + (d[i] - c[i]) * fx[i]);
                high + (low - high) * fy[i]
            })
        })
    }
}

/// A LUT and how much of it to use, from 0 to 1.
pub type Grade<'a> = (&'a Lut, f32);

/// A frame with the way from a place in the output to the stored pixels.
struct Canvas<'a> {
    luma: Plane<'a>,
    first: Plane<'a>,
    second: Option<Plane<'a>>,
    kind: u8,
    turns: u8,
    lens: Option<Lens>,
    stored: (f32, f32),
    corner: (f64, f64),
    scale: (f64, f64),
}

impl<'a> Canvas<'a> {
    fn new(
        frame: &'a Video,
        turns: u8,
        crop: Rect,
        lens: Option<Lens>,
        width: usize,
        height: usize,
    ) -> anyhow::Result<Self> {
        let (fw, fh) = (frame.width() as usize, frame.height() as usize);
        let (cw, ch) = (fw.div_ceil(2), fh.div_ceil(2));
        let (kind, split) = match frame.format() {
            Pixel::P010LE => (HIGH10, false),
            Pixel::NV12 => (EIGHT, false),
            Pixel::YUV420P10LE => (LOW10, true),
            Pixel::YUV420P | Pixel::YUVJ420P => (EIGHT, true),
            other => anyhow::bail!("unsupported pixel format {other:?}"),
        };
        let display_h = if turns % 2 == 1 { fw } else { fh } as f64;
        Ok(Self {
            luma: Plane::new(frame, 0, fw, fh, 1, kind)?,
            first: Plane::new(frame, 1, cw, ch, if split { 1 } else { 2 }, kind)?,
            second: if split {
                Some(Plane::new(frame, 2, cw, ch, 1, kind)?)
            } else {
                None
            },
            kind,
            turns,
            lens,
            stored: (fw as f32, fh as f32),
            corner: (crop.x, display_h - crop.y - crop.h),
            scale: (crop.w / width as f64, crop.h / height as f64),
        })
    }

    /// The stored positions of output positions `x`, `x + step`, and so on. All count in pixels from the top left corner.
    #[inline(always)]
    fn places(&self, x: f64, step: f64, y: f64) -> (Group, Group) {
        let (start, step) = (
            (self.corner.0 + x * self.scale.0) as f32,
            (step * self.scale.0) as f32,
        );
        let mut u: Group = std::array::from_fn(|i| start + i as f32 * step);
        let mut v: Group = [(self.corner.1 + y * self.scale.1) as f32; N];
        if let Some(lens) = &self.lens {
            lens.filmed_all(&mut u, &mut v)
        }
        let (w, h) = self.stored;
        match self.turns {
            0 => (u, v),
            1 => (v, u.map(|u| h - u)),
            2 => (u.map(|u| w - u), v.map(|v| h - v)),
            _ => (v.map(|v| w - v), u),
        }
    }

    #[inline(always)]
    fn light<const KIND: u8>(&self, (x, y): &(Group, Group)) -> Group {
        self.luma
            .samples::<KIND, 1>(&x.map(|x| x - 0.5), &y.map(|y| y - 0.5))[0]
    }

    /// Colour samples sit on the left of each pair of pixels, and halfway down.
    #[inline(always)]
    fn colour<const KIND: u8>(&self, (x, y): &(Group, Group)) -> [Group; 2] {
        let (x, y) = (x.map(|x| (x - 0.5) / 2.), y.map(|y| (y - 1.) / 2.));
        match &self.second {
            None => self.first.samples::<KIND, 2>(&x, &y),
            Some(second) => [
                self.first.samples::<KIND, 1>(&x, &y)[0],
                second.samples::<KIND, 1>(&x, &y)[0],
            ],
        }
    }

    /// Red, green and blue from 0 to 1, graded.
    #[inline(always)]
    fn rgb<const KIND: u8>(&self, at: &(Group, Group), grade: Option<Grade>) -> [Group; 3] {
        let (l, [u, v]) = (
            self.light::<KIND>(at).map(|l| (l - 64.) / 876.),
            self.colour::<KIND>(at)
                .map(|c| c.map(|c| (c - 512.) / 896.)),
        );
        let mut out: [Group; 3] = [
            std::array::from_fn(|i| l[i] + 1.5748 * v[i]),
            std::array::from_fn(|i| l[i] - 0.187324 * u[i] - 0.468124 * v[i]),
            std::array::from_fn(|i| l[i] + 1.8556 * u[i]),
        ];
        if let Some((lut, amount)) = grade {
            for i in 0..N {
                let graded = lut.apply([out[0][i], out[1][i], out[2][i]]);
                for k in 0..3 {
                    out[k][i] += (graded[k] - out[k][i]) * amount
                }
            }
        }
        out
    }
}

/// Runs `$call::<KIND>` for the canvas's way of storing samples.
macro_rules! for_kind {
    ($canvas:expr, $call:ident($($arg:expr),*)) => {
        match $canvas.kind { HIGH10 => $call::<HIGH10>($($arg),*), LOW10 => $call::<LOW10>($($arg),*), _ => $call::<EIGHT>($($arg),*) }
    };
}

/// What to draw of a frame.
#[derive(Clone)]
pub struct Shot {
    /// Pixels of the upright picture, y going up.
    pub crop: Rect,
    pub lens: Option<Lens>,
    /// A LUT and how much of it to use, from 0 to 1.
    pub grade: Option<(Arc<Lut>, f32)>,
    pub width: usize,
    pub height: usize,
}

/// A shot as the programs for graphics chips need it. They declare the same fields in this order.
#[repr(C)]
pub(crate) struct Geometry {
    corner: [f32; 2],
    scale: [f32; 2],
    stored: [f32; 2],
    lens_centre: [f32; 2],
    lens_radius: f32,
    lens_scale: f32,
    /// 0 without a lens correction.
    lens_amount: f32,
    /// Turns a sample into its 10-bit value.
    ten_bits: f32,
    grade: f32,
    /// 0 without a LUT.
    lut_size: u32,
    turns: u32,
    /// Samples for each pixel of the screen, in each direction.
    samples: u32,
}

impl Geometry {
    /// `width` and `height` are those of the stored frame.
    pub fn new((width, height): (usize, usize), turns: u8, shot: &Shot, ten_bits: f32) -> Self {
        let upright_height = if turns % 2 == 1 { width } else { height } as f64;
        let scale = (
            shot.crop.w / shot.width as f64,
            shot.crop.h / shot.height as f64,
        );
        let lens = shot.lens;
        Self {
            corner: [
                shot.crop.x as f32,
                (upright_height - shot.crop.y - shot.crop.h) as f32,
            ],
            scale: [scale.0 as f32, scale.1 as f32],
            stored: [width as f32, height as f32],
            lens_centre: lens.map_or([0.; 2], |l| [l.centre.0 as f32, l.centre.1 as f32]),
            lens_radius: lens.map_or(1., |l| l.radius as f32),
            lens_scale: lens.map_or(1., |l| l.scale as f32),
            lens_amount: lens.map_or(0., |l| l.amount as f32),
            ten_bits,
            grade: shot.grade.as_ref().map_or(0., |(_, amount)| *amount),
            lut_size: shot.grade.as_ref().map_or(0, |(lut, _)| lut.size as u32),
            turns: turns as u32,
            // One sample spans two stored pixels, so this many leave none out.
            samples: (scale.0.max(scale.1) / 2.).ceil().clamp(1., 4.) as u32,
        }
    }

    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub fn words(&self) -> [u32; 16] {
        let [a, b, c, d] = [self.corner, self.scale, self.stored, self.lens_centre]
            .map(|pair| pair.map(f32::to_bits));
        [
            a[0],
            a[1],
            b[0],
            b[1],
            c[0],
            c[1],
            d[0],
            d[1],
            self.lens_radius.to_bits(),
            self.lens_scale.to_bits(),
            self.lens_amount.to_bits(),
            self.ten_bits.to_bits(),
            self.grade.to_bits(),
            self.lut_size,
            self.turns,
            self.samples,
        ]
    }
}

/// Draws a frame for the screen, in the quickest way.
pub fn show(frame: &Video, turns: u8, shot: &Shot) -> anyhow::Result<Bgra> {
    let (w, h) = (frame.width() as usize, frame.height() as usize);
    let (w, h) = if turns % 2 == 1 { (h, w) } else { (w, h) };
    let whole = (shot.crop.w, shot.crop.h) == (w as f64, h as f64);
    if !whole || shot.lens.is_some() || shot.grade.is_some() {
        return preview(frame, turns, shot);
    }
    let step = (w as f64 / shot.width as f64).round().max(1.) as usize;
    convert(frame, turns, Region { x: 0, y: 0, w, h }, step)
}

/// Draws a frame for the screen.
pub fn preview(frame: &Video, turns: u8, shot: &Shot) -> anyhow::Result<Bgra> {
    let (width, height) = (shot.width, shot.height);
    let canvas = Canvas::new(frame, turns, shot.crop, shot.lens, width, height)?;
    let grade = shot.grade.as_ref().map(|(lut, amount)| (&**lut, *amount));
    let mut data = vec![255u8; width * height * 4];
    data.par_chunks_mut(width * 4)
        .enumerate()
        .for_each(|(y, row)| for_kind!(canvas, preview_row(&canvas, grade, y, row)));
    Ok(Bgra {
        width,
        height,
        data,
    })
}

fn preview_row<const KIND: u8>(canvas: &Canvas, grade: Option<Grade>, y: usize, row: &mut [u8]) {
    for (n, pixels) in row.chunks_mut(N * 4).enumerate() {
        let c = canvas.rgb::<KIND>(
            &canvas.places((n * N) as f64 + 0.5, 1., y as f64 + 0.5),
            grade,
        );
        for (i, pixel) in pixels.chunks_exact_mut(4).enumerate() {
            for k in 0..3 {
                pixel[k] = (c[2 - k][i] * 255. + 0.5) as u8
            }
        }
    }
}

#[inline(always)]
fn put(row: &mut [u8], i: usize, v: f32, deep: bool) {
    if deep {
        row[i * 2..i * 2 + 2].copy_from_slice(
            &((v.max(0.).min(1023.) + 0.5) as u16)
                .min(1023)
                .wrapping_shl(6)
                .to_le_bytes(),
        );
    } else {
        row[i] = (v / 4. + 0.5) as u8;
    }
}

/// The brightness and colour planes of a picture made by `draw`.
fn planes(out: &mut Video) -> (&mut [u8], usize, &mut [u8], usize) {
    let (ys, cs, height) = (out.stride(0), out.stride(1), out.height() as usize);
    // SAFETY: `out` was allocated with this size. Its two planes do not overlap, and they are borrowed as long as `out`.
    unsafe {
        let raw = out.as_mut_ptr();
        (
            std::slice::from_raw_parts_mut((*raw).data[0], ys * height),
            ys,
            std::slice::from_raw_parts_mut((*raw).data[1], cs * height / 2),
            cs,
        )
    }
}

/// Draws the pictures of an export: on the graphics chip if the encoder takes them from there, otherwise on the processor.
struct Artist {
    turns: u8,
    deep: bool,
    #[cfg(target_os = "macos")]
    metal: Option<crate::metal::Metal>,
    chip: Option<Chip>,
    /// The encoder wants the two colour values of 10-bit pictures in planes of their own.
    splits: bool,
    /// Where pictures for the encoder are made. None if it takes them from ordinary memory.
    frames: Option<Frames>,
}

impl Artist {
    #[cfg(target_os = "macos")]
    fn new(source: &mut Source, (width, height): (usize, usize), deep: bool) -> Self {
        let make = || -> anyhow::Result<_> {
            let frames = Frames::new(width, height, layout(deep))?;
            Ok((crate::metal::Metal::new()?, frames))
        };
        let (metal, frames) = make()
            .inspect_err(|error| log::warn!("not exporting with Metal: {error}"))
            .ok()
            .unzip();
        source.leaves_frames = metal.is_some();
        Self {
            turns: source.info.turns,
            deep,
            splits: false,
            chip: if metal.is_none() { Chip::find() } else { None },
            metal,
            frames,
        }
    }
    #[cfg(not(target_os = "macos"))]
    fn new(source: &mut Source, _: (usize, usize), deep: bool) -> Self {
        Self {
            turns: source.info.turns,
            deep,
            splits: false,
            chip: Chip::find(),
            frames: None,
        }
    }

    /// The graphics memory that an encoder takes pictures from, if it does.
    fn frames_for(&self, encoder: &str) -> Option<&Frames> {
        self.frames
            .as_ref()
            .filter(|_| encoder.ends_with("_videotoolbox"))
    }
    /// Tells which encoder was opened.
    fn draws_for(&mut self, encoder: &str) {
        if self.frames_for(encoder).is_none() {
            self.frames = None
        }
        self.splits = encoder == "libx265"
    }

    /// Starts a picture. Later ones can be started before this one is finished.
    fn start(
        &mut self,
        frame: Rc<Video>,
        shot: Shot,
        marks: Vec<Mark>,
        pts: i64,
    ) -> anyhow::Result<Job> {
        let mut progress = Progress::Waiting;
        #[cfg(target_os = "macos")]
        if let (Some(metal), Some(frames)) = (&mut self.metal, &self.frames)
            && frame.format() == Pixel::VIDEOTOOLBOX
        {
            let mut out = frames.empty()?;
            metal.draw_film(&frame, self.turns, &shot, &mut out)?;
            progress = Progress::InGraphicsMemory(out)
        }
        if matches!(progress, Progress::Waiting)
            && let Some(chip) = &mut self.chip
        {
            match chip.start_film(&frame, self.turns, &shot, self.deep) {
                Ok(pending) => progress = Progress::Started(pending),
                Err(error) => log::warn!("drawing this frame on the processor: {error}"),
            }
        }
        Ok(Job {
            frame,
            shot,
            marks,
            pts,
            progress,
        })
    }

    fn finish(&mut self, job: Job) -> anyhow::Result<Video> {
        let mut drawn = None;
        match job.progress {
            Progress::InGraphicsMemory(mut out) => {
                if !job.marks.is_empty() {
                    let mut mapped = frames::map(&out, layout(self.deep))?;
                    paint(&mut mapped, &job.marks, self.deep)
                }
                describe(&mut out);
                out.set_pts(Some(job.pts));
                return Ok(out);
            }
            Progress::Started(pending) => {
                if let Some(chip) = &mut self.chip {
                    drawn = chip
                        .finish_film(pending)
                        .inspect_err(|e| log::warn!("drawing this frame on the processor: {e}"))
                        .ok()
                }
            }
            Progress::Waiting => {}
        }
        let mut out = match drawn {
            Some(drawn) => drawn,
            None => {
                let copy = download(&job.frame)?;
                let frame = copy.as_ref().unwrap_or(&job.frame);
                draw(frame, self.turns, &job.shot, self.deep)?
            }
        };
        paint(&mut out, &job.marks, self.deep);
        if let Some(frames) = &self.frames {
            out = frames.upload(&out)?;
            describe(&mut out)
        }
        if self.splits {
            out = split(&out)
        }
        out.set_pts(Some(job.pts));
        Ok(out)
    }
}

/// Turns P010 into YUV420P10, which has the 10 bits at the bottom and three planes.
fn split(packed: &Video) -> Video {
    let (width, height) = (packed.width() as usize, packed.height() as usize);
    let mut out = Video::new(Pixel::YUV420P10LE, width as u32, height as u32);
    describe(&mut out);
    // The plane and the place in a row that the samples come from, and how far they are apart.
    for (plane, (from, first, step)) in [(0, 0, 1), (1, 0, 2), (1, 1, 2)].into_iter().enumerate() {
        let count = if plane == 0 { width } else { width / 2 };
        let (stride, from_stride) = (out.stride(plane), packed.stride(from));
        let rows = packed.data(from).par_chunks(from_stride);
        out.data_mut(plane)
            .par_chunks_mut(stride)
            .zip(rows)
            .take(if plane == 0 { height } else { height / 2 })
            .for_each(|(to, row)| {
                let samples = row.as_chunks::<2>().0.iter().skip(first).step_by(step);
                for (to, sample) in to
                    .as_chunks_mut::<2>()
                    .0
                    .iter_mut()
                    .zip(samples)
                    .take(count)
                {
                    *to = (u16::from_le_bytes(*sample) >> 6).to_le_bytes()
                }
            })
    }
    out
}

/// As many pictures are in the works at once. More would only take more memory.
const AT_ONCE: usize = 3;

/// A picture for the encoder that is not finished yet.
struct Job {
    /// Kept in case the graphics chip fails.
    frame: Rc<Video>,
    shot: Shot,
    marks: Vec<Mark>,
    pts: i64,
    progress: Progress,
}

enum Progress {
    Waiting,
    Started(Pending),
    /// Drawn where the encoder takes it from.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    InGraphicsMemory(Video),
}

pub(crate) fn layout(deep: bool) -> Pixel {
    if deep { Pixel::P010LE } else { Pixel::NV12 }
}

/// A picture for an encoder, with any content.
pub(crate) fn empty(deep: bool, width: usize, height: usize) -> Video {
    let mut out = Video::new(layout(deep), width as u32, height as u32);
    describe(&mut out);
    out
}

fn describe(out: &mut Video) {
    out.set_color_space(ff::color::Space::BT709);
    out.set_color_range(ff::color::Range::MPEG);
}

/// Draws a frame for an encoder, as P010 (`deep`) or NV12.
pub fn draw(frame: &Video, turns: u8, shot: &Shot, deep: bool) -> anyhow::Result<Video> {
    let (width, height) = (shot.width, shot.height);
    let canvas = Canvas::new(frame, turns, shot.crop, shot.lens, width, height)?;
    let grade = shot.grade.as_ref().map(|(lut, amount)| (&**lut, *amount));
    let mut out = empty(deep, width, height);
    let (y_plane, ys, c_plane, cs) = planes(&mut out);
    y_plane
        .par_chunks_mut(ys * 2)
        .zip(c_plane.par_chunks_mut(cs))
        .enumerate()
        .for_each(|(pair, (rows, colours))| {
            for_kind!(
                canvas,
                draw_rows(&canvas, grade, pair, rows, ys, colours, width, deep)
            )
        });
    Ok(out)
}

/// Two rows of brightness and the row of colours that belongs to them.
#[allow(clippy::too_many_arguments)]
fn draw_rows<const KIND: u8>(
    canvas: &Canvas,
    grade: Option<Grade>,
    pair: usize,
    rows: &mut [u8],
    ys: usize,
    colours: &mut [u8],
    width: usize,
    deep: bool,
) {
    let mut sums = if grade.is_some() {
        vec![[0f32; 2]; width]
    } else {
        vec![]
    };
    for r in 0..2 {
        let row = &mut rows[r * ys..][..width * if deep { 2 } else { 1 }];
        for from in (0..width).step_by(N) {
            let at = canvas.places(from as f64 + 0.5, 1., (pair * 2 + r) as f64 + 0.5);
            let count = N.min(width - from);
            if grade.is_none() {
                let l = canvas.light::<KIND>(&at);
                for i in 0..count {
                    put(row, from + i, l[i], deep)
                }
                continue;
            }
            let c = canvas.rgb::<KIND>(&at, grade);
            for i in 0..count {
                let [l, u, v] = yuv([c[0][i], c[1][i], c[2][i]]);
                put(row, from + i, l, deep);
                sums[from + i][0] += u;
                sums[from + i][1] += v;
            }
        }
    }
    if grade.is_none() {
        for from in (0..width / 2).step_by(N) {
            let c = canvas.colour::<KIND>(&canvas.places(
                from as f64 * 2. + 0.5,
                2.,
                pair as f64 * 2. + 1.,
            ));
            for i in 0..N.min(width / 2 - from) {
                for lane in 0..2 {
                    put(colours, (from + i) * 2 + lane, c[lane][i], deep)
                }
            }
        }
        return;
    }
    for x in 0..width / 2 {
        let (a, b, c) = (
            sums[(x * 2).saturating_sub(1)],
            sums[x * 2],
            sums[x * 2 + 1],
        );
        for lane in 0..2 {
            put(
                colours,
                x * 2 + lane,
                (a[lane] + 2. * b[lane] + c[lane]) / 8.,
                deep,
            )
        }
    }
}

/// 10-bit BT.709 values in video range.
#[inline(always)]
fn yuv([r, g, b]: [f32; 3]) -> [f32; 3] {
    let l = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    [
        l * 876. + 64.,
        (b - l) / 1.8556 * 896. + 512.,
        (r - l) / 1.5748 * 896. + 512.,
    ]
}

/// Draws lines and dots over a picture made by `draw`.
fn paint(out: &mut Video, marks: &[Mark], deep: bool) {
    let (width, height) = (out.width() as usize, out.height() as usize);
    let (luma, ys, colours, cs) = planes(out);
    let get = |row: &[u8], i: usize| {
        if deep {
            (u16::from_le_bytes([row[i * 2], row[i * 2 + 1]]) >> 6) as f32
        } else {
            row[i] as f32 * 4.
        }
    };
    for mark in marks {
        let [l, u, v] = yuv(mark.colour);
        let ((ax, ay), (bx, by)) = (mark.from, mark.to);
        // How much of a pixel `size` wide the mark covers.
        let cover = |x: f32, y: f32, size: f32| {
            let (dx, dy) = (bx - ax, by - ay);
            let along = if dx == 0. && dy == 0. {
                0.
            } else {
                (((x - ax) * dx + (y - ay) * dy) / (dx * dx + dy * dy)).clamp(0., 1.)
            };
            let away = (x - ax - dx * along).hypot(y - ay - dy * along);
            ((mark.radius - away) / size + 0.5).clamp(0., 1.) * mark.alpha
        };
        let span = |a: f32, b: f32, limit: usize, size: f32| {
            let low = ((a.min(b) - mark.radius) / size - 1.).max(0.) as usize;
            low..(((a.max(b) + mark.radius) / size + 2.).max(0.) as usize).min(limit)
        };
        for y in span(ay, by, height, 1.) {
            let row = &mut luma[y * ys..(y + 1) * ys];
            for x in span(ax, bx, width, 1.) {
                let (k, old) = (cover(x as f32 + 0.5, y as f32 + 0.5, 1.), get(row, x));
                if k > 0. {
                    put(row, x, old + (l - old) * k, deep)
                }
            }
        }
        for y in span(ay, by, height / 2, 2.) {
            let row = &mut colours[y * cs..(y + 1) * cs];
            for x in span(ax, bx, width / 2, 2.) {
                let k = cover(x as f32 * 2. + 0.5, y as f32 * 2. + 1., 2.);
                if k == 0. {
                    continue;
                }
                for (i, new) in [(x * 2, u), (x * 2 + 1, v)] {
                    let old = get(row, i);
                    put(row, i, old + (new - old) * k, deep)
                }
            }
        }
    }
}

/// A frame of 256 by 128 with smooth waves of brightness and colour, stored in any way that `Canvas` reads.
#[cfg(test)]
pub(crate) fn test_frame(format: Pixel) -> Video {
    let mut frame = Video::new(format, 256, 128);
    let split = matches!(format, Pixel::YUV420P10LE | Pixel::YUV420P);
    for plane in 0..if split { 3 } else { 2 } {
        let (width, height) = if plane == 0 { (256, 128) } else { (128, 64) };
        let lanes = if plane == 1 && !split { 2 } else { 1 };
        let stride = frame.stride(plane);
        let rows = frame.data_mut(plane).chunks_mut(stride).take(height);
        for (y, row) in rows.enumerate() {
            for x in 0..width * lanes {
                let (across, down) = ((x / lanes) as f32 / width as f32, y as f32 / height as f32);
                let lane = if plane == 2 { 1 } else { x % lanes };
                let wave = (across * 9. + down * 5. + lane as f32 * 2.).sin();
                let value = (512. + wave * if plane == 0 { 250. } else { 60. }) as u16;
                let bytes = match format {
                    Pixel::P010LE => value << 6,
                    _ => value,
                }
                .to_le_bytes();
                match format {
                    Pixel::P010LE | Pixel::YUV420P10LE => {
                        row[x * 2..x * 2 + 2].copy_from_slice(&bytes)
                    }
                    _ => row[x] = (value >> 2) as u8,
                }
            }
        }
    }
    frame
}

/// Swaps red and blue, and makes green darker.
#[cfg(test)]
pub(crate) fn test_lut() -> Lut {
    let mut text = String::from("LUT_3D_SIZE 2\n");
    for i in 0..8 {
        text += &format!("{} {} {}\n", i >> 2, (i >> 1 & 1) as f32 * 0.8, i & 1)
    }
    Lut::parse(&text).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shot(
        crop: Rect,
        lens: Option<Lens>,
        grade: Option<(Arc<Lut>, f32)>,
        width: usize,
        height: usize,
    ) -> Shot {
        Shot {
            crop,
            lens,
            grade,
            width,
            height,
        }
    }

    /// 10-bit test frame: brightness rises to the right by 1 and downwards by 2 per pixel, colour is flat.
    fn ramp() -> Video {
        let mut f = Video::new(Pixel::P010LE, 128, 64);
        let s = f.stride(0);
        for y in 0..64 {
            for x in 0..128 {
                f.data_mut(0)[y * s + x * 2..][..2]
                    .copy_from_slice(&((100 + x + 2 * y) as u16 * 64).to_le_bytes())
            }
        }
        let s = f.stride(1);
        for y in 0..32 {
            for x in 0..64 {
                for l in 0..2 {
                    f.data_mut(1)[y * s + x * 4 + l * 2..][..2]
                        .copy_from_slice(&([400u16, 600][l] * 64).to_le_bytes())
                }
            }
        }
        f
    }
    fn read(f: &Video, plane: usize, i: usize, y: usize) -> f32 {
        let at = y * f.stride(plane) + i * 2;
        (u16::from_le_bytes([f.data(plane)[at], f.data(plane)[at + 1]]) >> 6) as f32
    }

    #[test]
    fn a_crop_at_the_filmed_size_copies_pixels_exactly() {
        // y goes up: this is 16 pixels below the top.
        let out = draw(
            &ramp(),
            0,
            &shot(
                Rect {
                    x: 10.,
                    y: 16.,
                    w: 32.,
                    h: 32.,
                },
                None,
                None,
                32,
                32,
            ),
            true,
        )
        .unwrap();
        assert_eq!(read(&out, 0, 0, 0), (100 + 10 + 2 * 16) as f32);
        assert_eq!(read(&out, 0, 31, 31), (100 + 41 + 2 * 47) as f32);
        assert_eq!((read(&out, 1, 0, 0), read(&out, 1, 1, 0)), (400., 600.));
    }

    #[test]
    fn sideways_frames_come_out_upright() {
        // Clockwise turn: the top left of the upright picture is the bottom left of the stored one.
        let out = draw(
            &ramp(),
            1,
            &shot(
                Rect {
                    x: 0.,
                    y: 0.,
                    w: 64.,
                    h: 128.,
                },
                None,
                None,
                64,
                128,
            ),
            true,
        )
        .unwrap();
        assert_eq!(read(&out, 0, 0, 0), (100 + 2 * 63) as f32);
        assert_eq!(read(&out, 0, 63, 0), 100.);
        assert_eq!(read(&out, 0, 63, 127), (100 + 127) as f32);
    }

    #[test]
    fn a_lut_that_changes_nothing_changes_nothing() {
        let mut text = String::from("LUT_3D_SIZE 2\n");
        for b in 0..2 {
            for g in 0..2 {
                for r in 0..2 {
                    text += &format!("{r} {g} {b}\n")
                }
            }
        }
        let lut = Arc::new(Lut::parse(&text).unwrap());
        // Mid grey with a little colour, so that nothing is cut off at 0 or 1.
        let mut f = ramp();
        let s = f.stride(0);
        for y in 0..64 {
            for x in 0..128 {
                f.data_mut(0)[y * s + x * 2..][..2]
                    .copy_from_slice(&((400 + x + y) as u16 * 64).to_le_bytes())
            }
        }
        let crop = Rect {
            x: 0.,
            y: 0.,
            w: 128.,
            h: 64.,
        };
        let (a, b) = (
            draw(&f, 0, &shot(crop, None, None, 64, 32), true).unwrap(),
            draw(
                &f,
                0,
                &shot(crop, None, Some((lut.clone(), 1.)), 64, 32),
                true,
            )
            .unwrap(),
        );
        for y in 0..32 {
            for x in 0..64 {
                assert!((read(&a, 0, x, y) - read(&b, 0, x, y)).abs() <= 1.);
                assert!((read(&a, 1, x, y / 2) - read(&b, 1, x, y / 2)).abs() <= 1.);
            }
        }
    }

    #[test]
    fn marks_are_painted_where_they_should_be() {
        for deep in [true, false] {
            let mut out = draw(
                &ramp(),
                0,
                &shot(
                    Rect {
                        x: 0.,
                        y: 0.,
                        w: 128.,
                        h: 64.,
                    },
                    None,
                    None,
                    128,
                    64,
                ),
                deep,
            )
            .unwrap();
            let line = Mark {
                from: (20., 30.),
                to: (60., 30.),
                radius: 3.,
                colour: [1., 1., 1.],
                alpha: 1.,
            };
            // One mark is far outside the picture.
            paint(
                &mut out,
                &[
                    line,
                    Mark {
                        from: (-90., -90.),
                        to: (-80., 500.),
                        ..line
                    },
                ],
                deep,
            );
            let light = |x: usize, y: usize| {
                if deep {
                    read(&out, 0, x, y)
                } else {
                    out.data(0)[y * out.stride(0) + x] as f32 * 4.
                }
            };
            assert!((light(40, 30) - 940.).abs() < 4. && (light(19, 30) - 940.).abs() < 4.);
            assert!((light(40, 40) - 220.).abs() < 4. && (light(70, 30) - 230.).abs() < 4.);
            if deep {
                assert_eq!((read(&out, 1, 40, 15), read(&out, 1, 41, 15)), (512., 512.))
            }
        }
    }

    #[test]
    fn the_preview_shows_the_same_picture_as_the_export() {
        let crop = Rect {
            x: 10.,
            y: 16.,
            w: 32.,
            h: 32.,
        };
        let shown = preview(&ramp(), 0, &shot(crop, None, None, 32, 32)).unwrap();
        let drawn = draw(&ramp(), 0, &shot(crop, None, None, 32, 32), true).unwrap();
        for (x, y) in [(0, 0), (31, 5), (12, 30)] {
            let p = &shown.data[(y * 32 + x) * 4..][..3];
            let light = (0.0722 * p[0] as f32 + 0.7152 * p[1] as f32 + 0.2126 * p[2] as f32) / 255.
                * 876.
                + 64.;
            // Colours below black are cut off in RGB, so compare only roughly.
            assert!(
                (light - read(&drawn, 0, x, y)).abs() < 25.,
                "{light} {}",
                read(&drawn, 0, x, y)
            );
        }
    }

    /// On a Mac this draws on the graphics chip, and the marks go over the picture in its memory.
    #[test]
    #[cfg(target_os = "macos")]
    fn marks_look_the_same_on_pictures_from_the_graphics_chip() {
        let Ok(mut metal) = crate::metal::Metal::new() else {
            eprintln!("not tested: there is no graphics chip");
            return;
        };
        let crop = Rect {
            x: 0.,
            y: 0.,
            w: 128.,
            h: 64.,
        };
        let shot = shot(crop, None, None, 128, 64);
        let marks = [Mark {
            from: (10., 10.),
            to: (90., 40.),
            radius: 4.,
            colour: [1., 0.2, 0.1],
            alpha: 0.8,
        }];
        let frames = Frames::new(128, 64, Pixel::P010LE).unwrap();
        let mut there = frames.empty().unwrap();
        let stored = frames.upload(&ramp()).unwrap();
        metal.draw_film(&stored, 0, &shot, &mut there).unwrap();
        paint(
            &mut frames::map(&there, Pixel::P010LE).unwrap(),
            &marks,
            true,
        );
        let there = download(&there).unwrap().unwrap();
        let plain = draw(&ramp(), 0, &shot, true).unwrap();
        let mut here = draw(&ramp(), 0, &shot, true).unwrap();
        paint(&mut here, &marks, true);
        let mut changed = 0;
        for y in 0..64 {
            for x in 0..128 {
                let (a, b) = (read(&there, 0, x, y), read(&here, 0, x, y));
                assert!((a - b).abs() <= 2., "{a} instead of {b} at {x} {y}");
                changed += (b != read(&plain, 0, x, y)) as usize
            }
        }
        assert!(changed > 500, "the marks are missing");
    }

    #[test]
    fn splitting_planes_keeps_every_value() {
        let packed = test_frame(Pixel::P010LE);
        let (split, wanted) = (split(&packed), test_frame(Pixel::YUV420P10LE));
        for (plane, width, height) in [(0, 256, 128), (1, 128, 64), (2, 128, 64)] {
            for y in 0..height {
                let row = |f: &Video| f.data(plane)[y * f.stride(plane)..][..width * 2].to_vec();
                assert!(row(&split) == row(&wanted), "row {y} of plane {plane}")
            }
        }
    }
}
