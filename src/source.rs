use ffmpeg_next::{self as ff, ffi, format::Pixel, frame::Video, media::Type};
use std::{path::Path, ptr};

#[derive(Clone, Debug)]
pub struct Info {
    pub width: usize,
    pub height: usize,
    pub duration: f64,
    pub fps: f64,
    /// `fps` as an exact fraction.
    pub rate: ff::Rational,
    pub turns: u8,
    pub hardware: Option<&'static str>,
}

/// Reads the video track of a file and decodes it, on the graphics chip where possible.
pub struct Source {
    input: ff::format::context::Input,
    stream: usize,
    pub time_base: ff::Rational,
    start: f64,
    decoder: ff::decoder::Video,
    pub info: Info,
    draining: bool,
    /// Frames stay on the graphics chip if they were decoded there; `download` copies one from it.
    pub leaves_frames: bool,
}

// SAFETY: FFmpeg contexts are not tied to the thread that made them. `Source` has no shared access to them (no `Sync`),
// so only one thread uses them at a time.
unsafe impl Send for Source {}

impl Source {
    /// `keyframes`: read and decode only those, which skips most of the file.
    pub fn open(path: &Path, software: bool, keyframes: bool) -> anyhow::Result<Self> {
        ff::init()?;
        // Problems are returned as errors; FFmpeg's own messages would only fill the terminal.
        ff::log::set_level(ff::log::Level::Fatal);
        let mut input = ff::format::input(path)?;
        let stream = input
            .streams()
            .best(Type::Video)
            .ok_or(ff::Error::StreamNotFound)?;
        let index = stream.index();
        let time_base = stream.time_base();
        let rate = match stream.avg_frame_rate() {
            r if r.numerator() > 0 && r.denominator() > 0 => r,
            _ => ff::Rational(30, 1),
        };
        let fps = f64::from(rate);
        let start = match stream.start_time() {
            ffi::AV_NOPTS_VALUE => 0.,
            t => t as f64 * f64::from(time_base),
        };
        let parameters = stream.parameters();
        // SAFETY: `parameters` lives until it is given to the context below.
        let turns = unsafe { quarter_turns(parameters.as_ptr()) };
        let mut context = ff::codec::context::Context::from_parameters(parameters)?;
        let hardware = if software {
            None
        } else {
            // SAFETY: `context` is valid and not open yet.
            unsafe { use_hardware(context.as_mut_ptr()) }
        };
        if hardware.is_none() {
            context.set_threading(ff::threading::Config {
                kind: ff::threading::Type::Frame,
                count: 0,
            });
        }
        if keyframes {
            // SAFETY: `context` is valid and not open yet, so its fields may be set.
            unsafe {
                (*context.as_mut_ptr()).skip_frame = ffi::AVDiscard::AVDISCARD_NONKEY;
                (*context.as_mut_ptr()).flags |= ffi::AV_CODEC_FLAG_LOW_DELAY as i32;
            }
        }
        let decoder = context.decoder().video()?;
        // Camera files carry audio and telemetry tracks that would only cost reading time.
        for mut other in input.streams_mut() {
            let discard = if other.index() != index {
                ffi::AVDiscard::AVDISCARD_ALL
            } else if keyframes {
                ffi::AVDiscard::AVDISCARD_NONKEY
            } else {
                ffi::AVDiscard::AVDISCARD_DEFAULT
            };
            // SAFETY: the stream belongs to `input`, which is borrowed for this loop.
            unsafe { (*other.as_mut_ptr()).discard = discard };
        }
        let (w, h) = (decoder.width() as usize, decoder.height() as usize);
        let (width, height) = if turns % 2 == 1 { (h, w) } else { (w, h) };
        let duration = input.duration() as f64 / f64::from(ffi::AV_TIME_BASE);
        let info = Info {
            width,
            height,
            duration,
            fps,
            rate,
            turns,
            hardware,
        };
        Ok(Self {
            input,
            stream: index,
            time_base,
            start,
            decoder,
            info,
            draining: false,
            leaves_frames: false,
        })
    }

    pub fn seek(&mut self, time: f64) -> Result<(), ff::Error> {
        let at = ((time + self.start + 0.001).max(0.) * f64::from(ffi::AV_TIME_BASE)) as i64;
        self.input.seek(at, ..at)?;
        self.decoder.flush();
        self.draining = false;
        Ok(())
    }

    /// The last frame of the clip.
    pub fn last_frame(&mut self) -> Result<Option<(Video, f64)>, ff::Error> {
        self.seek(self.info.duration)?;
        let mut last = None;
        while let Some(frame) = self.next(f64::MIN)? {
            last = Some(frame)
        }
        Ok(last)
    }

    /// The next frame at or after `from`. Earlier ones are decoded but not copied off the graphics chip.
    pub fn next(&mut self, from: f64) -> Result<Option<(Video, f64)>, ff::Error> {
        let mut frame = Video::empty();
        loop {
            match self.decoder.receive_frame(&mut frame) {
                Ok(()) => {
                    let time = frame.timestamp().unwrap_or(0) as f64 * f64::from(self.time_base)
                        - self.start;
                    if time >= from {
                        let copy = if self.leaves_frames {
                            None
                        } else {
                            download(&frame)?
                        };
                        return Ok(Some((copy.unwrap_or(frame), time)));
                    }
                }
                Err(ff::Error::Eof) => return Ok(None),
                Err(ff::Error::Other { errno }) if errno == ff::error::EAGAIN => {
                    if self.draining {
                        return Ok(None);
                    }
                    let mut packet = ff::Packet::empty();
                    match packet.read(&mut self.input) {
                        Ok(()) if packet.stream() == self.stream => {
                            self.decoder.send_packet(&packet)?
                        }
                        Ok(()) => {}
                        Err(ff::Error::Eof) => {
                            self.draining = true;
                            self.decoder.send_eof()?;
                        }
                        Err(error) => return Err(error),
                    }
                }
                Err(error) => return Err(error),
            }
        }
    }
}

/// Copies a frame from graphics memory to ordinary memory. None if it is already there.
pub fn download(frame: &Video) -> Result<Option<Video>, ff::Error> {
    if !matches!(
        frame.format(),
        Pixel::VIDEOTOOLBOX | Pixel::D3D11 | Pixel::VAAPI | Pixel::CUDA
    ) {
        return Ok(None);
    }
    let mut copy = Video::empty();
    // SAFETY: both are valid frames; FFmpeg allocates the memory of the empty one.
    match unsafe { ffi::av_hwframe_transfer_data(copy.as_mut_ptr(), frame.as_ptr(), 0) } {
        0 => Ok(Some(copy)),
        code => Err(ff::Error::from(code)),
    }
}

/// # Safety
/// `context` must be valid and not open yet.
unsafe fn use_hardware(context: *mut ffi::AVCodecContext) -> Option<&'static str> {
    use ffi::AVHWDeviceType::*;
    let kinds = if cfg!(target_os = "macos") {
        vec![(AV_HWDEVICE_TYPE_VIDEOTOOLBOX, "VideoToolbox")]
    } else if cfg!(windows) {
        vec![(AV_HWDEVICE_TYPE_D3D11VA, "Direct3D 11")]
    } else {
        vec![
            (AV_HWDEVICE_TYPE_CUDA, "CUDA"),
            (AV_HWDEVICE_TYPE_VAAPI, "VA-API"),
        ]
    };
    for (kind, name) in kinds {
        let mut device = ptr::null_mut();
        // SAFETY: `device` receives a new reference, which the context takes over below.
        if unsafe {
            ffi::av_hwdevice_ctx_create(&mut device, kind, ptr::null(), ptr::null_mut(), 0)
        } == 0
        {
            // FFmpeg picks the matching hardware format by itself, or falls back to the processor.
            // SAFETY: the caller promises a valid context.
            unsafe { (*context).hw_device_ctx = device };
            return Some(name);
        }
    }
    None
}

/// Clockwise quarter turns from the file's rotation flag.
///
/// # Safety
/// `parameters` must be valid.
unsafe fn quarter_turns(parameters: *const ffi::AVCodecParameters) -> u8 {
    // SAFETY: the caller promises valid parameters, and FFmpeg checks the size of a display matrix when it reads the file.
    unsafe {
        let side = ffi::av_packet_side_data_get(
            (*parameters).coded_side_data,
            (*parameters).nb_coded_side_data,
            ffi::AVPacketSideDataType::AV_PKT_DATA_DISPLAYMATRIX,
        );
        if side.is_null() {
            return 0;
        }
        let degrees = -ffi::av_display_rotation_get((*side).data as *const i32);
        ((degrees / 90.).round() as i32).rem_euclid(4) as u8
    }
}
