//! Frames in graphics memory that an encoder takes as they are.

use ffmpeg_next::{self as ff, ffi, format::Pixel, frame::Video};
#[cfg(target_os = "macos")]
use std::ptr;

/// Makes frames of one size and format.
pub struct Frames {
    context: *mut ffi::AVBufferRef,
}

// SAFETY: FFmpeg counts references to the context and takes frames from its pool safely across threads.
unsafe impl Send for Frames {}
// SAFETY: as above; `Frames` itself never changes after it was made.
unsafe impl Sync for Frames {}

impl Frames {
    /// `stored` tells how the samples lie in graphics memory.
    #[cfg(target_os = "macos")]
    pub fn new(width: usize, height: usize, stored: Pixel) -> Result<Self, ff::Error> {
        let mut device = ptr::null_mut();
        // SAFETY: `device` receives a reference, which is given back below. The fields are set before the context is
        // used, and a context that cannot be used is given back by `drop`.
        unsafe {
            check(ffi::av_hwdevice_ctx_create(
                &mut device,
                ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VIDEOTOOLBOX,
                ptr::null(),
                ptr::null_mut(),
                0,
            ))?;
            let frames = Self {
                context: ffi::av_hwframe_ctx_alloc(device),
            };
            ffi::av_buffer_unref(&mut device);
            if frames.context.is_null() {
                return Err(ff::Error::from(ffi::AVERROR(ff::error::ENOMEM)));
            }
            let fields = (*frames.context).data.cast::<ffi::AVHWFramesContext>();
            (*fields).format = Pixel::VIDEOTOOLBOX.into();
            (*fields).sw_format = stored.into();
            (*fields).width = width as i32;
            (*fields).height = height as i32;
            check(ffi::av_hwframe_ctx_init(frames.context))?;
            Ok(frames)
        }
    }

    /// Makes an encoder expect these frames.
    pub fn attach(&self, encoder: &mut ff::encoder::video::Video) {
        // SAFETY: the encoder is not open yet, so its fields may be set. It gives back its reference when it is freed.
        unsafe { (*encoder.as_mut_ptr()).hw_frames_ctx = ffi::av_buffer_ref(self.context) }
    }

    /// A frame with any content.
    pub fn empty(&self) -> Result<Video, ff::Error> {
        let mut frame = Video::empty();
        // SAFETY: both are valid, and the frame holds its own reference to the memory.
        check(unsafe { ffi::av_hwframe_get_buffer(self.context, frame.as_mut_ptr(), 0) })?;
        Ok(frame)
    }

    /// Copies a frame from ordinary memory.
    pub fn upload(&self, frame: &Video) -> Result<Video, ff::Error> {
        let mut copy = self.empty()?;
        // SAFETY: both are valid frames of the same size.
        check(unsafe { ffi::av_hwframe_transfer_data(copy.as_mut_ptr(), frame.as_ptr(), 0) })?;
        Ok(copy)
    }
}

impl Drop for Frames {
    fn drop(&mut self) {
        // SAFETY: this reference is ours. Frames and encoders that are still in use have their own.
        unsafe { ffi::av_buffer_unref(&mut self.context) }
    }
}

/// Lets the processor read and change a frame in graphics memory, where the two share memory. The result must be
/// dropped before anything else uses the frame.
pub fn map(frame: &Video, stored: Pixel) -> Result<Video, ff::Error> {
    let mut mapped = Video::empty();
    mapped.set_format(stored);
    let flags = ffi::AV_HWFRAME_MAP_READ as i32 | ffi::AV_HWFRAME_MAP_WRITE as i32;
    // SAFETY: both are valid, and the mapped frame keeps the other one alive.
    check(unsafe { ffi::av_hwframe_map(mapped.as_mut_ptr(), frame.as_ptr(), flags) })?;
    Ok(mapped)
}

fn check(code: i32) -> Result<(), ff::Error> {
    if code < 0 {
        Err(ff::Error::from(code))
    } else {
        Ok(())
    }
}
