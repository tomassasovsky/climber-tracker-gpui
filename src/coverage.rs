//! Where along the clip the followed person was seen.

use crate::framing::Sample;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Seen,
    Guessed,
    Lost,
    Absent,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Coverage {
    pub start: f64,
    pub end: f64,
    pub kind: Kind,
}

/// Seen; guessed (a gap of up to 3 s, bridged); lost (longer: the camera waits); absent (before the first or after the last sighting).
pub fn coverage(samples: &[Sample]) -> Vec<Coverage> {
    let (Some(first), Some(last)) = (samples.first(), samples.last()) else {
        return vec![];
    };
    let seen: Vec<f64> = samples
        .iter()
        .filter(|s| s.rect.is_some())
        .map(|s| s.time)
        .collect();
    let (Some(&a), Some(&b)) = (seen.first(), seen.last()) else {
        return vec![Coverage {
            start: first.time,
            end: last.time,
            kind: Kind::Absent,
        }];
    };
    let mut steps: Vec<f64> = samples.windows(2).map(|w| w[1].time - w[0].time).collect();
    steps.sort_by(f64::total_cmp);
    let step = steps.get(steps.len() / 2).copied().unwrap_or(1.);
    let (mut out, mut from) = (vec![], a);
    let mut add = |start: f64, end: f64, kind| {
        if end > start {
            out.push(Coverage { start, end, kind })
        }
    };
    add(first.time, a, Kind::Absent);
    for w in seen.windows(2) {
        if w[1] - w[0] <= step * 1.5 {
            continue;
        }
        add(from, w[0], Kind::Seen);
        add(
            w[0],
            w[1],
            if w[1] - w[0] > 3. {
                Kind::Lost
            } else {
                Kind::Guessed
            },
        );
        from = w[1];
    }
    add(from, b, Kind::Seen);
    add(b, last.time, Kind::Absent);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One sample a second; `x` marks a sighting.
    fn kinds(seen: &str) -> Vec<(f64, f64, Kind)> {
        let samples: Vec<Sample> = seen
            .chars()
            .enumerate()
            .map(|(i, c)| Sample {
                time: i as f64,
                rect: (c == 'x').then_some([[0.4, 0.4], [0.1, 0.2]]),
                anchor: None,
                keypoints: None,
            })
            .collect();
        coverage(&samples)
            .iter()
            .map(|c| (c.start, c.end, c.kind))
            .collect()
    }

    #[test]
    fn short_gaps_are_guessed_and_long_ones_lost() {
        use Kind::*;
        assert_eq!(
            kinds(".xxx.xx....xx."),
            [
                (0., 1., Absent),
                (1., 3., Seen),
                (3., 5., Guessed),
                (5., 6., Seen),
                (6., 11., Lost),
                (11., 12., Seen),
                (12., 13., Absent),
            ]
        );
    }

    #[test]
    fn nobody_seen() {
        assert_eq!(kinds("..."), [(0., 2., Kind::Absent)]);
        assert_eq!(kinds(""), []);
    }
}
