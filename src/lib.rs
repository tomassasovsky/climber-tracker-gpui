//! The parts that do not need a window: reading video, finding people, framing and export.

pub mod analysis;
pub mod chip;
pub mod convert;
pub mod coverage;
pub mod detect;
pub mod frames;
pub mod framing;
pub mod identity;
pub mod lut;
#[cfg(target_os = "macos")]
pub mod metal;
pub mod project;
pub mod render;
pub mod skeleton;
pub mod sound;
pub mod source;
pub mod timing;
