//! Slow motion and frame rates.

use ffmpeg_next::Rational;
use serde::{Deserialize, Serialize};

/// Part of the clip to play slowly, in seconds of the clip.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Slow {
    #[serde(default = "crate::project::new_id")]
    pub id: String,
    pub start: f64,
    pub end: f64,
}
impl Slow {
    pub fn new(start: f64, end: f64) -> Self {
        Self {
            id: crate::project::new_id(),
            start,
            end,
        }
    }
}

/// A part of the clip that plays at one speed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Piece {
    pub out: f64,
    pub source: f64,
    pub length: f64,
    pub slowdown: f64,
}

/// Output time → clip time for a clip with slowed parts.
#[derive(Clone, Debug)]
pub struct TimeMap {
    pub pieces: Vec<Piece>,
    pub duration: f64,
}

impl TimeMap {
    pub fn new(start: f64, end: f64, slow: &[Slow], slowdown: f64) -> Self {
        let mut slow: Vec<&Slow> = slow.iter().collect();
        slow.sort_by(|a, b| a.start.total_cmp(&b.start));
        let (mut pieces, mut at, mut out) = (vec![], start, 0.);
        let mut add = |at: &mut f64, to: f64, slowdown: f64| {
            let length = to - *at;
            if length <= 0.001 {
                return;
            }
            pieces.push(Piece {
                out,
                source: *at,
                length,
                slowdown,
            });
            out += length * slowdown;
            *at = to;
        };
        for s in slow {
            if s.end <= at || s.start >= end {
                continue;
            }
            let from = s.start.max(at);
            add(&mut at, from, 1.);
            add(&mut at, s.end.min(end), slowdown);
        }
        add(&mut at, end, 1.);
        Self {
            pieces,
            duration: out,
        }
    }

    pub fn source(&self, time: f64) -> f64 {
        let Some(p) = self
            .pieces
            .iter()
            .rev()
            .find(|p| p.out <= time)
            .or(self.pieces.first())
        else {
            return time;
        };
        p.source + (time - p.out) / p.slowdown
    }

    pub fn has_slow_parts(&self) -> bool {
        self.pieces.iter().any(|p| p.slowdown != 1.)
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq)]
pub enum Rate {
    #[default]
    #[serde(rename = "Same as source")]
    Source,
    #[serde(rename = "30")]
    Fps30,
    #[serde(rename = "24")]
    Fps24,
}
impl Rate {
    pub const ALL: [(Self, &'static str); 3] = [
        (Self::Source, "Same as source"),
        (Self::Fps30, "30"),
        (Self::Fps24, "24"),
    ];

    /// Frames a second. A 59.94 source gives 29.97 and 23.976, so slow motion lands on whole source frames.
    pub fn of(self, source: Rational) -> Rational {
        let fps = f64::from(source);
        let ntsc = (fps * 1.001 - (fps * 1.001).round()).abs() < 0.005
            && (fps - fps.round()).abs() > 0.005;
        let whole = match self {
            Self::Source => return source,
            Self::Fps30 => 30,
            Self::Fps24 => 24,
        };
        if ntsc {
            Rational(whole * 1000, 1001)
        } else {
            Rational(whole, 1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_parts_map_back_to_the_source() {
        let map = TimeMap::new(10., 20., &[Slow::new(12., 14.)], 2.5);
        assert!((map.duration - 13.).abs() < 1e-9); // 8 s as filmed and 2 s stretched to 5
        for (out, source) in [(0., 10.), (2., 12.), (4.5, 13.), (7., 14.), (13., 20.)] {
            assert!((map.source(out) - source).abs() < 1e-9)
        }
        assert!(!TimeMap::new(0., 5., &[Slow::new(6., 8.)], 2.).has_slow_parts());
    }

    #[test]
    fn frame_rates_match_the_source_family() {
        assert_eq!(Rate::Fps24.of(Rational(60000, 1001)), Rational(24000, 1001));
        assert_eq!(Rate::Fps30.of(Rational(25, 1)), Rational(30, 1));
        assert_eq!(
            Rate::Source.of(Rational(60000, 1001)),
            Rational(60000, 1001)
        );
    }
}
