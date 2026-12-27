//! Draws decoded frames for the screen: on the graphics chip where that is supported, otherwise on the processor.

#[cfg(target_os = "macos")]
use climber_tracker::metal::Metal;
use climber_tracker::{
    chip::Chip,
    convert::Bgra,
    render::{self, Shot},
    source::{Source, download},
};
use ffmpeg_next::frame::Video;
use gpui::RenderImage;
use parking_lot::Mutex;
use std::sync::Arc;

#[derive(Clone)]
pub enum Image {
    /// In GPUI's image atlas, so the window has to free it.
    Bitmap(Arc<RenderImage>),
    #[cfg(target_os = "macos")]
    Surface(climber_tracker::metal::Surface),
}

pub struct Painter {
    turns: u8,
    #[cfg(target_os = "macos")]
    metal: Option<Mutex<Metal>>,
    chip: Option<Mutex<Chip>>,
}

impl Painter {
    /// Also tells `source` whether to leave frames on the graphics chip.
    #[cfg(target_os = "macos")]
    pub fn new(source: &mut Source) -> Self {
        let metal = Metal::new()
            .inspect_err(|error| log::warn!("not drawing with Metal: {error}"))
            .ok();
        source.leaves_frames = metal.is_some();
        Self {
            turns: source.info.turns,
            chip: if metal.is_none() {
                Chip::find().map(Mutex::new)
            } else {
                None
            },
            metal: metal.map(Mutex::new),
        }
    }

    #[cfg(not(target_os = "macos"))]
    pub fn new(source: &mut Source) -> Self {
        Self {
            turns: source.info.turns,
            chip: Chip::find().map(Mutex::new),
        }
    }

    pub fn paint(&self, frame: &Video, shot: &Shot) -> anyhow::Result<Image> {
        #[cfg(target_os = "macos")]
        if let Some(metal) = &self.metal
            && frame.format() == ffmpeg_next::format::Pixel::VIDEOTOOLBOX
        {
            match metal.lock().draw(frame, self.turns, shot) {
                Ok(surface) => return Ok(Image::Surface(surface)),
                Err(error) => log::warn!("drawing this frame on the processor: {error}"),
            }
        }
        let copy = download(frame)?;
        let drawn = self.draw(copy.as_ref().unwrap_or(frame), shot)?;
        let buffer =
            image::RgbaImage::from_raw(drawn.width as u32, drawn.height as u32, drawn.data)
                .ok_or_else(|| anyhow::anyhow!("the picture has the wrong size"))?;
        let frame = image::Frame::new(buffer);
        Ok(Image::Bitmap(Arc::new(RenderImage::new(vec![frame]))))
    }

    /// Draws a frame from ordinary memory.
    fn draw(&self, frame: &Video, shot: &Shot) -> anyhow::Result<Bgra> {
        if let Some(chip) = &self.chip {
            match chip.lock().draw(frame, self.turns, shot) {
                Ok(drawn) => return Ok(drawn),
                Err(error) => log::warn!("drawing this frame on the processor: {error}"),
            }
        }
        render::show(frame, self.turns, shot)
    }
}
