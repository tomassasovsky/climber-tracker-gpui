//! The climber's joints over time, drawn over the picture.

use crate::framing::{Lens, Rect, Sample};

const BONES: [(usize, usize); 12] = [
    (5, 7),
    (7, 9),
    (6, 8),
    (8, 10),
    (5, 6),
    (5, 11),
    (6, 12),
    (11, 12),
    (11, 13),
    (13, 15),
    (12, 14),
    (14, 16),
];
/// Joints are only drawn between analysed frames this close together. One a second is too few to follow limbs.
const MAX_GAP: f64 = 0.2;

/// A line with round ends, in output pixels from the top left. A dot has both ends in the same place.
#[derive(Clone, Copy, Debug)]
pub struct Mark {
    pub from: (f32, f32),
    pub to: (f32, f32),
    pub radius: f32,
    pub colour: [f32; 3],
    pub alpha: f32,
}

#[derive(Clone, Default)]
pub struct Skeleton(Vec<(f64, Vec<[f32; 3]>)>);

impl Skeleton {
    /// Only tracks made with Precise analysis are dense enough.
    pub fn is_usable(samples: &[Sample]) -> bool {
        let times: Vec<f64> = samples
            .iter()
            .filter(|s| s.keypoints.is_some())
            .map(|s| s.time)
            .collect();
        let mut steps: Vec<f64> = times.windows(2).map(|w| w[1] - w[0]).collect();
        steps.sort_by(f64::total_cmp);
        steps.get(steps.len() / 2).is_some_and(|s| *s < MAX_GAP)
    }

    pub fn new(samples: &[Sample]) -> Self {
        let mut all: Vec<_> = samples
            .iter()
            .filter_map(|s| Some((s.time, s.keypoints.clone().filter(|k| k.len() == 17)?)))
            .collect();
        all.sort_by(|a, b| a.0.total_cmp(&b.0));
        Self(all)
    }

    fn joints(&self, time: f64) -> Option<Vec<[f32; 3]>> {
        let i = self.0.partition_point(|s| s.0 <= time);
        let (a, b) = (self.0.get(i.checked_sub(1)?)?, self.0.get(i)?);
        if b.0 - a.0 >= MAX_GAP {
            return None;
        }
        let f = ((time - a.0) / (b.0 - a.0)) as f32;
        Some(
            a.1.iter()
                .zip(&b.1)
                .map(|(p, q)| {
                    [
                        p[0] + (q[0] - p[0]) * f,
                        p[1] + (q[1] - p[1]) * f,
                        p[2].min(q[2]),
                    ]
                })
                .collect(),
        )
    }

    /// What to draw at a time, for a crop (picture pixels, y going up) of a picture shown at `size`.
    pub fn marks(
        &self,
        time: f64,
        crop: Rect,
        picture: (f64, f64),
        size: (f64, f64),
        lens: Option<Lens>,
    ) -> Vec<Mark> {
        let Some(joints) = self.joints(time) else {
            return vec![];
        };
        let place = |j: &[f32; 3]| {
            let filmed = (j[0] as f64 * picture.0, j[1] as f64 * picture.1);
            let (x, y) = lens.map_or(filmed, |l| l.corrected(filmed.0, filmed.1));
            (
                ((x - crop.x) / crop.w * size.0) as f32,
                ((1. - (y - crop.y) / crop.h) * size.1) as f32,
            )
        };
        let clear = |i: usize| joints[i][2] > 0.4;
        let bones = BONES
            .iter()
            .filter(|(a, b)| clear(*a) && clear(*b))
            .map(|&(a, b)| Mark {
                from: place(&joints[a]),
                to: place(&joints[b]),
                radius: size.1 as f32 / 480.,
                colour: [0.2, 1., 0.5],
                alpha: 0.9,
            });
        let dots = (5..17).filter(|&i| clear(i)).map(|i| Mark {
            from: place(&joints[i]),
            to: place(&joints[i]),
            radius: size.1 as f32 / 180.,
            colour: [1.; 3],
            alpha: 0.95,
        });
        bones.chain(dots).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(step: f64) -> Vec<Sample> {
        (0..10)
            .map(|i| Sample {
                time: i as f64 * step,
                rect: None,
                anchor: None,
                keypoints: Some(vec![[0.5, 0.1 * i as f32, 0.9]; 17]),
            })
            .collect()
    }

    #[test]
    fn needs_a_dense_track() {
        assert!(
            Skeleton::is_usable(&track(0.05))
                && !Skeleton::is_usable(&track(1.))
                && !Skeleton::is_usable(&[])
        );
        assert!(Skeleton::new(&track(1.)).joints(0.5).is_none());
    }

    #[test]
    fn marks_land_where_the_joints_are() {
        let crop = Rect {
            x: 0.,
            y: 100.,
            w: 200.,
            h: 100.,
        };
        let marks = Skeleton::new(&track(0.1)).marks(0.35, crop, (200., 400.), (400., 200.), None);
        assert_eq!(marks.len(), 24);
        // Height 0.35 of 400 is 140: 60 below the crop's top, at twice the size.
        assert!(
            (marks[0].from.0 - 200.).abs() < 0.01 && (marks[0].from.1 - 120.).abs() < 0.01,
            "{:?}",
            marks[0]
        );
    }
}
