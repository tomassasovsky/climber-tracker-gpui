//! The settings that are changed with a slider.

use climber_tracker::project::Project;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Slider {
    ClimberSize,
    Zoom,
    Smoothing,
    Headroom,
    Lens,
    Intensity,
}

impl Slider {
    pub fn range(self) -> (f64, f64) {
        match self {
            Self::ClimberSize => (0.15, 0.8),
            Self::Zoom => (1., 3.),
            Self::Smoothing => (0., 2.),
            Self::Headroom => (-0.3, 0.4),
            Self::Lens => (-0.3, 0.7),
            Self::Intensity => (0., 1.),
        }
    }
    pub fn of(self, p: &Project) -> f64 {
        match self {
            Self::ClimberSize => p.framing.climber_size,
            Self::Zoom => p.framing.zoom,
            Self::Smoothing => p.framing.smoothing,
            Self::Headroom => p.framing.headroom,
            Self::Lens => p.framing.lens,
            Self::Intensity => p.lut_intensity,
        }
    }
    pub(super) fn set(self, p: &mut Project, v: f64) {
        *match self {
            Self::ClimberSize => &mut p.framing.climber_size,
            Self::Zoom => &mut p.framing.zoom,
            Self::Smoothing => &mut p.framing.smoothing,
            Self::Headroom => &mut p.framing.headroom,
            Self::Lens => &mut p.framing.lens,
            Self::Intensity => &mut p.lut_intensity,
        } = v;
    }
    pub fn text(self, v: f64) -> String {
        match self {
            Self::ClimberSize | Self::Intensity => format!("{:.0}%", v * 100.),
            Self::Zoom => format!("{v:.2}×"),
            Self::Smoothing => format!("{v:.2} s"),
            Self::Headroom => format!("{v:+.2}"),
            Self::Lens => format!("{:+.0}", v * 100.),
        }
    }
}
