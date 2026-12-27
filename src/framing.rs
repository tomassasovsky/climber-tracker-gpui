//! The camera path: turns the tracked positions into a smooth crop.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// One tracked moment. Fractions of the picture, y going up.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Sample {
    pub time: f64,
    #[serde(default, rename = "box", skip_serializing_if = "Option::is_none")]
    pub rect: Option<[[f64; 2]; 2]>,
    /// The point the camera follows (the torso); without it the middle of the box.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keypoints: Option<Vec<[f32; 3]>>,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq)]
pub enum Aspect {
    #[default]
    #[serde(rename = "16:9")]
    Wide,
    #[serde(rename = "9:16")]
    Tall,
    #[serde(rename = "1:1")]
    Square,
    #[serde(rename = "4:5")]
    Portrait,
}
impl Aspect {
    pub const ALL: [(Self, &'static str); 4] = [
        (Self::Wide, "16:9"),
        (Self::Tall, "9:16"),
        (Self::Square, "1:1"),
        (Self::Portrait, "4:5"),
    ];
    /// Width divided by height.
    pub fn ratio(self) -> f64 {
        match self {
            Self::Wide => 16. / 9.,
            Self::Tall => 9. / 16.,
            Self::Square => 1.,
            Self::Portrait => 0.8,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq)]
pub enum Quality {
    #[serde(rename = "1080p")]
    Hd,
    #[serde(rename = "4K")]
    Uhd,
    /// Keeps every filmed pixel of the crop.
    #[default]
    #[serde(rename = "Native crop")]
    Native,
}
impl Quality {
    pub const ALL: [(Self, &'static str); 3] = [
        (Self::Hd, "1080p"),
        (Self::Uhd, "4K"),
        (Self::Native, "Native crop"),
    ];
}

/// Settings saved by an older version lack the newer ones; those keep their defaults.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub aspect: Aspect,
    /// 1 is the largest crop that fits the picture, 2 half that width and height.
    pub zoom: f64,
    /// How slowly the camera reacts: the spread of the smoothing, in seconds.
    pub smoothing: f64,
    /// Space above the climber, as a fraction of the crop's height.
    pub headroom: f64,
    /// Zoom by itself so that the climber keeps the same size. Replaces `zoom`.
    pub auto_zoom: bool,
    /// With automatic zoom: the climber's height as a fraction of the crop's height.
    pub climber_size: f64,
    /// Lens correction. 0 is as filmed.
    pub lens: f64,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            aspect: Aspect::Wide,
            zoom: 1.,
            smoothing: 0.5,
            headroom: 0.1,
            auto_zoom: false,
            climber_size: 0.4,
            lens: 0.,
        }
    }
}
/// Straightens what a wide lens bends (division model). Distances from the centre, corners at 1.
#[derive(Clone, Copy, Debug)]
pub struct Lens {
    pub(crate) amount: f64,
    pub(crate) centre: (f64, f64),
    pub(crate) radius: f64,
    pub(crate) scale: f64,
}

impl Lens {
    pub fn new(amount: f64, width: f64, height: f64) -> Option<Self> {
        if amount.abs() <= 0.001 {
            return None;
        }
        let amount = amount.clamp(-0.3, 0.7);
        Some(Self {
            amount,
            centre: (width / 2., height / 2.),
            radius: width.hypot(height) / 2.,
            scale: if amount < 0. { 1. / (1. - amount) } else { 1. },
        })
    }
    pub fn corrected(&self, x: f64, y: f64) -> (f64, f64) {
        let (u, v) = (
            (x - self.centre.0) / self.radius,
            (y - self.centre.1) / self.radius,
        );
        let k = self.radius / (1. - self.amount * (u * u + v * v)) / self.scale;
        (self.centre.0 + u * k, self.centre.1 + v * k)
    }
    /// Where a point of the corrected picture was filmed.
    pub fn filmed(&self, x: f64, y: f64) -> (f64, f64) {
        let (u, v) = (
            (x - self.centre.0) / self.radius * self.scale,
            (y - self.centre.1) / self.radius * self.scale,
        );
        let k = 2. * self.radius / (1. + (1. + 4. * self.amount * (u * u + v * v)).max(0.).sqrt());
        (self.centre.0 + u * k, self.centre.1 + v * k)
    }
    /// `filmed` for many points at once, with less precision: good to a few thousandths of a pixel.
    #[inline(always)]
    pub fn filmed_all<const N: usize>(&self, x: &mut [f32; N], y: &mut [f32; N]) {
        let (cx, cy, r, a) = (
            self.centre.0 as f32,
            self.centre.1 as f32,
            self.radius as f32,
            self.amount as f32,
        );
        let k = self.scale as f32 / r;
        for i in 0..N {
            let (u, v) = ((x[i] - cx) * k, (y[i] - cy) * k);
            let f = 2. * r / (1. + (1. + 4. * a * (u * u + v * v)).max(0.).sqrt());
            (x[i], y[i]) = (cx + u * f, cy + v * f);
        }
    }
    /// The edge of a straight crop as it lies in the filmed picture, where it is curved.
    pub fn outline(&self, r: Rect) -> Vec<(f64, f64)> {
        const STEPS: usize = 16;
        let corners = [
            (r.x, r.y),
            (r.x + r.w, r.y),
            (r.x + r.w, r.y + r.h),
            (r.x, r.y + r.h),
        ];
        (0..4 * STEPS)
            .map(|i| {
                let (a, b, f) = (
                    corners[i / STEPS],
                    corners[(i / STEPS + 1) % 4],
                    (i % STEPS) as f64 / STEPS as f64,
                );
                self.filmed(a.0 + (b.0 - a.0) * f, a.1 + (b.1 - a.1) * f)
            })
            .collect()
    }
}

pub struct CropPath {
    fps: f64,
    /// Picture pixels, y going up, one per frame.
    pub rects: Vec<Rect>,
    pub lens: Option<Lens>,
}

impl CropPath {
    pub fn full_crop(width: f64, height: f64, ratio: f64) -> (f64, f64) {
        if width / height > ratio {
            (height * ratio, height)
        } else {
            (width, width / ratio)
        }
    }

    /// The size of the exported picture.
    pub fn output_size(
        width: f64,
        height: f64,
        aspect: Aspect,
        quality: Quality,
    ) -> (usize, usize) {
        let even = |v: f64| (v / 2.).round() as usize * 2;
        let ratio = aspect.ratio();
        let short = match quality {
            Quality::Hd => 1080.,
            Quality::Uhd => 2160.,
            Quality::Native => {
                let (w, h) = Self::full_crop(width, height, ratio);
                return (even(w), even(h));
            }
        };
        if ratio >= 1. {
            (even(short * ratio), even(short))
        } else {
            (even(short), even(short / ratio))
        }
    }

    pub fn new(
        samples: &[Sample],
        width: f64,
        height: f64,
        fps: f64,
        duration: f64,
        s: &Settings,
    ) -> Self {
        let n = ((duration * fps).ceil() as usize + 1).max(1);
        let lens = Lens::new(s.lens, width, height);
        let place = |x: f64, y: f64| {
            lens.map_or((x, y), |l| {
                let p = l.corrected(x * width, y * height);
                (p.0 / width, p.1 / height)
            })
        };

        let mut raw: Vec<(f64, f64, f64)> = samples
            .iter()
            .filter_map(|s| {
                let b = s.rect?;
                let a = s
                    .anchor
                    .unwrap_or([b[0][0] + b[1][0] / 2., b[0][1] + b[1][1] / 2.]);
                let p = place(a[0], a[1]);
                Some((s.time, p.0, p.1))
            })
            .collect();
        raw.sort_by(|a, b| a.0.total_cmp(&b.0));
        // One sample on the wrong person is dropped instead of smeared.
        let valid = median(&raw, 1.5);
        let (mut xs, mut ys) = (vec![0.5; n], vec![0.5; n]);
        if let (Some(first), Some(last)) = (valid.first(), valid.last()) {
            let mut j = 0;
            for i in 0..n {
                let t = i as f64 / fps;
                while j + 1 < valid.len() && valid[j + 1].0 <= t {
                    j += 1
                }
                let p = if t <= first.0 {
                    (first.1, first.2)
                } else if j == valid.len() - 1 {
                    (last.1, last.2)
                } else {
                    let (a, b) = (valid[j], valid[j + 1]);
                    let gap = b.0 - a.0;
                    // Long gaps: hold still, then move over the last 1.5 s.
                    let f = if gap > 3. {
                        ((t - (b.0 - 1.5)) / 1.5).max(0.)
                    } else {
                        (t - a.0) / gap.max(1e-6)
                    };
                    (a.1 + (b.1 - a.1) * f, a.2 + (b.2 - a.2) * f)
                };
                (xs[i], ys[i]) = p;
            }
        }
        let (xs, ys) = (
            gaussian(&xs, s.smoothing * fps),
            gaussian(&ys, s.smoothing * fps),
        );

        let full = Self::full_crop(width, height, s.aspect.ratio());
        let mut scale = vec![1. / s.zoom.max(1.); n];
        if s.auto_zoom {
            let mut heights: Vec<(f64, f64)> = samples
                .iter()
                .filter_map(|s| {
                    let b = s.rect?;
                    let x = b[0][0] + b[1][0] / 2.;
                    Some((s.time, place(x, b[0][1] + b[1][1]).1 - place(x, b[0][1]).1))
                })
                .collect();
            heights.sort_by(|a, b| a.0.total_cmp(&b.0));
            if !heights.is_empty() {
                // A crouching climber is short for a moment, so take a high value over 4 s to each side.
                let steady: Vec<(f64, f64)> = heights
                    .iter()
                    .map(|p| {
                        let lo = heights.partition_point(|h| h.0 < p.0 - 4.);
                        let hi = heights.partition_point(|h| h.0 <= p.0 + 4.);
                        let mut v: Vec<f64> = heights[lo..hi].iter().map(|h| h.1).collect();
                        v.sort_by(f64::total_cmp);
                        (p.0, v[(v.len() * 3 / 4).min(v.len() - 1)])
                    })
                    .collect();
                let smallest = (1080. / full.0.min(full.1)).min(1.);
                let mut j = 0;
                for (i, scale) in scale.iter_mut().enumerate() {
                    let t = i as f64 / fps;
                    while j + 1 < steady.len() && steady[j + 1].0 <= t {
                        j += 1
                    }
                    let (a, b) = (steady[j], steady[(j + 1).min(steady.len() - 1)]);
                    let f = if b.0 > a.0 {
                        ((t - a.0) / (b.0 - a.0)).clamp(0., 1.)
                    } else {
                        0.
                    };
                    *scale = ((a.1 + (b.1 - a.1) * f) * height / s.climber_size.max(0.05) / full.1)
                        .max(smallest)
                        .min(1.);
                }
                scale = gaussian(&scale, s.smoothing.max(0.25) * 3. * fps);
            }
        }
        let rects = (0..n)
            .map(|i| {
                let (w, h) = (full.0 * scale[i], full.1 * scale[i]);
                let cx = (xs[i] * width).max(w / 2.).min(width - w / 2.);
                let cy = (ys[i] * height + s.headroom * h)
                    .max(h / 2.)
                    .min(height - h / 2.);
                Rect {
                    x: cx - w / 2.,
                    y: cy - h / 2.,
                    w,
                    h,
                }
            })
            .collect();
        Self { fps, rects, lens }
    }

    pub fn at(&self, time: f64) -> Rect {
        let f = (time * self.fps).max(0.);
        let i = (f as usize).min(self.rects.len() - 1);
        let (a, b, k) = (
            self.rects[i],
            self.rects[(i + 1).min(self.rects.len() - 1)],
            f - i as f64,
        );
        Rect {
            x: a.x + (b.x - a.x) * k,
            y: a.y + (b.y - a.y) * k,
            w: a.w + (b.w - a.w) * k,
            h: a.h + (b.h - a.h) * k,
        }
    }
}

fn median(points: &[(f64, f64, f64)], window: f64) -> Vec<(f64, f64, f64)> {
    if points.len() <= 2 {
        return points.to_vec();
    }
    points
        .iter()
        .map(|p| {
            let near = &points[points.partition_point(|q| q.0 < p.0 - window)
                ..points.partition_point(|q| q.0 <= p.0 + window)];
            let middle = |get: fn(&(f64, f64, f64)) -> f64| {
                let mut v: Vec<f64> = near.iter().map(get).collect();
                v.sort_by(f64::total_cmp);
                v[v.len() / 2]
            };
            (p.0, middle(|q| q.1), middle(|q| q.2))
        })
        .collect()
}

fn gaussian(x: &[f64], sigma: f64) -> Vec<f64> {
    if sigma < 0.5 || x.len() < 2 {
        return x.to_vec();
    }
    let r = (3. * sigma).ceil() as isize;
    let kernel: Vec<f64> = (-r..=r)
        .map(|i| (-(i * i) as f64 / (2. * sigma * sigma)).exp())
        .collect();
    let total: f64 = kernel.iter().sum();
    let last = x.len() as isize - 1;
    (0..=last)
        .map(|i| {
            kernel
                .iter()
                .enumerate()
                .map(|(k, w)| x[(i + k as isize - r).clamp(0, last) as usize] * w)
                .sum::<f64>()
                / total
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lens_correction_undoes_itself() {
        for amount in [-0.3, -0.1, 0.1, 0.7] {
            let lens = Lens::new(amount, 2880., 3840.).unwrap();
            for (x, y) in [(0., 0.), (100., 3000.), (1440., 1920.), (2880., 1.)] {
                let f = lens.filmed(x, y);
                assert!((-0.001..=2880.001).contains(&f.0) && (-0.001..=3840.001).contains(&f.1));
                let back = lens.corrected(f.0, f.1);
                assert!((back.0 - x).abs() < 1e-6 && (back.1 - y).abs() < 1e-6);
            }
        }
    }

    /// A climb from the bottom edge to the top edge, with a gap.
    fn climb() -> Vec<Sample> {
        (0..=60)
            .map(|t| Sample {
                time: t as f64,
                rect: (!(20..24).contains(&t))
                    .then_some([[0.45, 0.9 * t as f64 / 60.], [0.1, 0.1]]),
                anchor: None,
                keypoints: None,
            })
            .collect()
    }

    #[test]
    fn the_crop_stays_inside_the_picture_and_keeps_its_shape() {
        for (aspect, name) in Aspect::ALL {
            for auto_zoom in [false, true] {
                let path = CropPath::new(
                    &climb(),
                    2160.,
                    3840.,
                    30.,
                    60.,
                    &Settings {
                        aspect,
                        auto_zoom,
                        ..Default::default()
                    },
                );
                for r in &path.rects {
                    assert!(
                        r.x >= -0.001
                            && r.y >= -0.001
                            && r.x + r.w <= 2160.001
                            && r.y + r.h <= 3840.001,
                        "{name} {r:?}"
                    );
                    assert!((r.w / r.h - aspect.ratio()).abs() < 0.01, "{name} {r:?}");
                }
            }
        }
    }

    #[test]
    fn the_crop_moves_smoothly_and_contains_the_climber() {
        let path = CropPath::new(&climb(), 2160., 3840., 30., 60., &Settings::default());
        for pair in path.rects.windows(2) {
            assert!((pair[1].y - pair[0].y).abs() < 10.)
        }
        for s in climb() {
            let (Some(b), r) = (s.rect, path.at(s.time)) else {
                continue;
            };
            let y = (b[0][1] + b[1][1] / 2.) * 3840.;
            assert!(y >= r.y && y <= r.y + r.h, "at {} s", s.time);
        }
    }

    #[test]
    fn sizes_of_exports() {
        let size = |a, q| CropPath::output_size(2880., 3840., a, q);
        assert_eq!(size(Aspect::Wide, Quality::Native), (2880, 1620));
        assert_eq!(size(Aspect::Wide, Quality::Hd), (1920, 1080));
        assert_eq!(size(Aspect::Tall, Quality::Uhd), (2160, 3840));
    }
}
