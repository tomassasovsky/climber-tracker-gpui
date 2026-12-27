//! Follows one person through the clip by identity, not by position.
//!
//! 1. Tracklets: everyone is tracked from frame to frame with strict motion and size limits and short coasting,
//!    so a tracklet is almost always one person.
//! 2. Identities: tracklets are joined across misses by solving one assignment problem for everyone at once.
//!    Two people seen at the same moment can never be joined, and every person keeps their own identity, so a
//!    climber on the next route or a belayer cannot inherit the selected climber just because the climber was
//!    missed for a while. A join needs plausible motion for the gap, a similar size and similar clothing colours.
//! 3. The target is the identity of the selected person. Where they are not detected, there is no box; the crop
//!    path holds or glides between the moments they are seen.

use crate::{
    detect::{Frame, Person, overlap},
    framing::Sample,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};

type Rect = [[f64; 2]; 2];

/// "The person to follow is in this box at this time": the first selection, or a later correction.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Pin {
    pub time: f64,
    #[serde(rename = "box")]
    pub rect: Rect,
}

/// One climb by one person: from leaving the ground to coming back (or leaving the picture).
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Climb {
    #[serde(default = "crate::project::new_id")]
    pub id: String,
    pub start: f64,
    pub end: f64,
    pub samples: Vec<Sample>,
}

#[derive(Clone, Debug)]
pub struct Settings {
    pub min_score: f32,
    /// How long a tracklet may go undetected and still continue.
    pub coast: f64,
    /// Longest gap a join may bridge.
    pub max_gap: f64,
    /// Cost of a tracklet ending or starting without a join (a join must cost less than both together).
    pub end_cost: f64,
    /// Median colour distance above which two tracklets are different people.
    pub max_colour: f32,
    /// After the followed person is gone, go on with whoever climbs next.
    pub follow_next: bool,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            min_score: MIN_SCORE,
            coast: 2.2,
            max_gap: 40.,
            end_cost: 1.5,
            max_colour: 0.42,
            follow_next: false,
        }
    }
}
pub const MIN_SCORE: f32 = 0.3;

/// A person in an analysed frame, with the track and the identity they were given.
pub struct Assignment {
    pub time: f64,
    pub track: usize,
    pub identity: usize,
    pub person: Person,
}

/// How far pins may be from the analysed frame they are matched to.
const PIN_REACH: f64 = 1.5;

#[derive(Clone, Copy, Debug)]
struct Det {
    f: usize,
    i: usize,
}

fn mid_x(r: &Rect) -> f64 {
    r[0][0] + r[1][0] / 2.
}
fn mid_y(r: &Rect) -> f64 {
    r[0][1] + r[1][1] / 2.
}
fn bottom(p: &Person) -> f64 {
    p.rect[0][1]
}
fn width(p: &Person) -> f64 {
    p.rect[1][0]
}
fn height(p: &Person) -> f64 {
    p.rect[1][1]
}

fn shared(a: &Rect, b: &Rect) -> f64 {
    let side =
        |i: usize| ((a[0][i] + a[1][i]).min(b[0][i] + b[1][i]) - a[0][i].max(b[0][i])).max(0.);
    side(0) * side(1)
}
fn joined(a: &Rect, b: &Rect) -> Rect {
    let low = |i: usize| a[0][i].min(b[0][i]);
    let size = |i: usize| (a[0][i] + a[1][i]).max(b[0][i] + b[1][i]) - low(i);
    [[low(0), low(1)], [size(0), size(1)]]
}

/// The middle value; for an even count the higher of the two.
fn middle(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}
fn middle32(mut v: Vec<f32>) -> f32 {
    if v.is_empty() {
        return 0.;
    }
    v.sort_by(f32::total_cmp);
    v[v.len() / 2]
}

impl Person {
    /// 0 is identical colours, 1 is nothing in common (Hellinger distance).
    pub fn colour_distance(&self, other: &[f32]) -> f32 {
        if self.signature.len() != other.len() || other.is_empty() {
            return 0.;
        }
        let common: f32 = self
            .signature
            .iter()
            .zip(other)
            .map(|(a, b)| (a * b).sqrt())
            .sum();
        (1. - common).max(0.).sqrt()
    }

    /// Midpoint of the shoulders and hips that are visible: steadier than the box centre, which moves every time
    /// an arm or leg reaches out.
    pub fn torso(&self) -> Option<[f64; 2]> {
        let seen: Vec<_> = [5, 6, 11, 12]
            .iter()
            .filter_map(|&i| self.keypoints.get(i))
            .filter(|k| k[2] > 0.5)
            .collect();
        if seen.len() < 2 {
            return None;
        }
        let mean = |i: usize| seen.iter().map(|k| k[i] as f64).sum::<f64>() / seen.len() as f64;
        Some([mean(0), mean(1)])
    }

    pub fn anchor(&self) -> [f64; 2] {
        self.torso()
            .unwrap_or([mid_x(&self.rect), mid_y(&self.rect) + height(self) * 0.1])
    }

    fn sample(&self, time: f64) -> Sample {
        Sample {
            time,
            rect: Some(self.rect),
            anchor: Some(self.anchor()),
            keypoints: Some(self.keypoints.clone()),
        }
    }

    fn found_by_second_look(&self) -> bool {
        self.second_look == Some(true)
    }
}

/// Overlap of two boxes, with extra credit when one contains the other's centre.
fn match_score(a: &Rect, b: &Rect) -> f64 {
    let inside = |r: &Rect, q: &Rect| {
        let (x, y) = (mid_x(q), mid_y(q));
        x >= r[0][0] && x < r[0][0] + r[1][0] && y >= r[0][1] && y < r[0][1] + r[1][1]
    };
    overlap(a, b)
        + if inside(a, b) || inside(b, a) {
            0.15
        } else {
            0.
        }
}
fn pin_score(rect: &Rect, time: f64, pin: &Pin) -> f64 {
    match_score(rect, &pin.rect) - 0.1 * (time - pin.time).abs()
}

/// Everyone in the clip, told apart.
struct Solution {
    frames: Vec<Frame>,
    tracks: Vec<Vec<Det>>,
    /// Track indices in time order.
    identities: Vec<Vec<usize>>,
    ground: Ground,
}
impl Solution {
    fn person(&self, d: Det) -> &Person {
        &self.frames[d.f].people[d.i]
    }
    fn time(&self, d: Det) -> f64 {
        self.frames[d.f].time
    }
    fn detections(&self, id: usize) -> Vec<Det> {
        self.identities[id]
            .iter()
            .flat_map(|&t| self.tracks[t].iter().copied())
            .collect()
    }
}

/// Follows the pinned person; one sample for every frame. With several pins on different identities, the track
/// changes from one to the other where the two come closest between the pins, because that is where a mix-up can
/// have happened.
pub fn solve(frames: &[Frame], pins: &[Pin], aspect: f64, settings: &Settings) -> Vec<Sample> {
    let mut pins = pins.to_vec();
    pins.sort_by(|a, b| a.time.total_cmp(&b.time));
    let mut input = frames.to_vec();
    // A pin where the detector saw nobody becomes a detection of its own.
    for pin in &pins {
        let away = |f: &Frame| (f.time - pin.time).abs();
        let Some(closest) = (0..input.len())
            .filter(|&f| away(&input[f]) <= PIN_REACH)
            .min_by(|&a, &b| away(&input[a]).total_cmp(&away(&input[b])))
        else {
            continue;
        };
        let known = input.iter().filter(|f| away(f) <= PIN_REACH).any(|f| {
            f.people.iter().any(|p| {
                p.score >= settings.min_score
                    && !p.found_by_second_look()
                    && pin_score(&p.rect, f.time, pin) > 0.2
            })
        });
        if !known {
            input[closest].people.push(Person {
                rect: pin.rect,
                score: 1.,
                keypoints: vec![[0.; 3]; 17],
                signature: vec![],
                second_look: None,
            });
        }
    }
    let s = identify(&input, aspect, settings);
    let mut identity = vec![0; s.tracks.len()];
    for (id, chain) in s.identities.iter().enumerate() {
        for &t in chain {
            identity[t] = id
        }
    }

    let mut targets: Vec<(f64, usize)> = vec![];
    for pin in &pins {
        let mut best: Option<(f64, usize)> = None;
        for (t, track) in s.tracks.iter().enumerate() {
            for &d in track
                .iter()
                .filter(|&&d| (s.time(d) - pin.time).abs() <= PIN_REACH)
            {
                let score = pin_score(&s.person(d).rect, s.time(d), pin);
                if score > 0.05 && best.is_none_or(|b| score > b.0) {
                    best = Some((score, t))
                }
            }
        }
        if let Some((_, track)) = best {
            targets.push((pin.time, identity[track]))
        }
    }

    // Which identity is followed from when to when.
    struct Part {
        id: usize,
        from: f64,
        to: f64,
    }
    let mut parts: Vec<Part> = vec![];
    for &(time, id) in &targets {
        let Some(last) = parts.last_mut() else {
            parts.push(Part {
                id,
                from: f64::NEG_INFINITY,
                to: f64::INFINITY,
            });
            continue;
        };
        if last.id == id {
            continue;
        }
        let previous = targets
            .iter()
            .rev()
            .find(|t| t.0 < time)
            .map_or(f64::NEG_INFINITY, |t| t.0);
        let cut = handover(&s, last.id, id, previous.max(last.from), time, aspect);
        last.to = cut;
        parts.push(Part {
            id,
            from: cut,
            to: f64::INFINITY,
        });
    }
    if settings.follow_next {
        let mut used: HashSet<usize> = parts.iter().map(|p| p.id).collect();
        while let Some(last) = parts.last_mut() {
            let Some(gone) = s.detections(last.id).last().map(|&d| s.time(d)) else {
                break;
            };
            // Next: the person on the wall who is there soonest after the current one is gone.
            let mut next: Option<(f64, usize)> = None;
            for id in (0..s.identities.len()).filter(|id| !used.contains(id)) {
                let first = s
                    .detections(id)
                    .into_iter()
                    .find(|&d| s.time(d) > gone && !s.ground.is_standing(s.person(d)));
                if let Some(d) = first
                    && next.is_none_or(|n| s.time(d) < n.0)
                {
                    next = Some((s.time(d), id))
                }
            }
            let Some((_, id)) = next else { break };
            used.insert(id);
            last.to = gone;
            parts.push(Part {
                id,
                from: gone,
                to: f64::INFINITY,
            });
        }
    }

    let mut pick: BTreeMap<usize, Det> = BTreeMap::new();
    for part in &parts {
        for d in s.detections(part.id) {
            if s.time(d) > part.from && s.time(d) <= part.to {
                pick.insert(d.f, d);
            }
        }
    }
    let filled = fill_gaps(&s, &pick, &input, aspect);
    s.frames
        .iter()
        .enumerate()
        .map(|(f, frame)| {
            match pick
                .get(&f)
                .map(|&d| s.person(d))
                .or(filled.get(&f).copied())
            {
                Some(p) => p.sample(frame.time),
                None => Sample {
                    time: frame.time,
                    rect: None,
                    anchor: None,
                    keypoints: None,
                },
            }
        })
        .collect()
}

/// Where the followed person was missed between two sightings, uses what the zoomed second look found there, if
/// its position, size and colours fit the sightings on both sides.
fn fill_gaps<'a>(
    s: &Solution,
    pick: &BTreeMap<usize, Det>,
    frames: &'a [Frame],
    aspect: f64,
) -> HashMap<usize, &'a Person> {
    let mut filled = HashMap::new();
    let known: Vec<(usize, &Person)> = pick.iter().map(|(&f, &d)| (f, s.person(d))).collect();
    for (n, pair) in known.windows(2).enumerate() {
        let ((a, first), (b, end)) = (pair[0], pair[1]);
        if b - a <= 1 || frames[b].time - frames[a].time > 30. {
            continue;
        }
        let around = &known[n.saturating_sub(4)..=(n + 5).min(known.len() - 1)];
        let size = middle(around.iter().map(|k| height(k.1)).collect());
        // Distance in plausible steps: 1 is the edge of what is possible in `dt` seconds.
        let step = |p: &Person, q: &Person, dt: f64| {
            let (u, v, h) = (p.anchor(), q.anchor(), size.max(height(p)).max(0.02));
            ((u[0] - v[0]) * aspect).hypot(u[1] - v[1]) / h / (0.7 + 0.5 * dt.min(4.))
        };
        let (mut last, mut last_time) = (first, frames[a].time);
        for f in a + 1..b {
            let others = &s.frames[f].people;
            let mut best: Option<(f64, &Person)> = None;
            for p in frames[f]
                .people
                .iter()
                .filter(|p| p.found_by_second_look() && p.score >= MIN_SCORE)
            {
                let h = height(p) / size.max(1e-3);
                if h <= 0.45 || h >= 1.8 {
                    continue;
                }
                let (before, after) = (
                    step(p, last, frames[f].time - last_time),
                    step(p, end, frames[b].time - frames[f].time),
                );
                let colour = middle32(
                    around
                        .iter()
                        .map(|k| p.colour_distance(&k.1.signature))
                        .collect(),
                ) as f64;
                // Bending over or hanging sideways shows other colours (shorts instead of shirt). Right where the
                // climber should be, with nobody else close, the position is the better evidence.
                let alone = !others.iter().any(|o| {
                    ((mid_x(&o.rect) - mid_x(&p.rect)) * aspect)
                        .hypot(mid_y(&o.rect) - mid_y(&p.rect))
                        < 1.5 * size.max(height(o))
                });
                let limit = if alone && before + after < 0.6 {
                    0.75
                } else {
                    0.5
                };
                if before >= 1. || after >= 1. || colour >= limit {
                    continue;
                }
                // Mostly the same box as somebody the first pass saw: that is the other person.
                if others.iter().any(|o| match_score(&o.rect, &p.rect) > 0.55) {
                    continue;
                }
                let cost = before + after + 2. * colour;
                if best.is_none_or(|b| cost < b.0) {
                    best = Some((cost, p))
                }
            }
            if let Some((_, p)) = best {
                filled.insert(f, p);
                (last, last_time) = (p, frames[f].time);
            }
        }
    }
    filled
}

/// The moment to change from identity `a` to identity `b` between two pins.
fn handover(s: &Solution, a: usize, b: usize, t0: f64, t1: f64, aspect: f64) -> f64 {
    // The corrected frame itself already belongs to the second person.
    let corrected = s
        .detections(b)
        .iter()
        .map(|&d| s.time(d))
        .min_by(|x, y| (x - t1).abs().total_cmp(&(y - t1).abs()))
        .unwrap_or(t1);
    let da: Vec<Det> = s
        .detections(a)
        .into_iter()
        .filter(|&d| s.time(d) >= t0 && s.time(d) < corrected)
        .collect();
    let db: Vec<Det> = s
        .detections(b)
        .into_iter()
        .filter(|&d| s.time(d) > t0 && s.time(d) <= corrected)
        .collect();
    let mut best: Option<(f64, f64)> = None;
    let mut j = 0;
    for &x in &da {
        while j < db.len() && s.time(db[j]) <= s.time(x) {
            j += 1
        }
        let Some(&y) = db.get(j) else { break };
        let (p, q, dt) = (s.person(x), s.person(y), s.time(y) - s.time(x));
        let h = height(p).max(height(q)).max(0.02);
        let (pa, qa) = (p.anchor(), q.anchor());
        let d = ((qa[0] - pa[0]) * aspect).hypot(qa[1] - pa[1]) / h / (1. + 0.3 * dt.min(3.));
        // Prefer a meeting shortly before the correction: that is what the user was looking at.
        let cost = d + 0.02 * dt + 0.01 * (t1 - s.time(x));
        if d < 1.5 && best.is_none_or(|b| cost < b.0) {
            best = Some((cost, s.time(x)))
        }
    }
    if let Some((_, cut)) = best {
        return cut;
    }
    // Never close: stay with the first person until just before the second pin.
    let last_a = da
        .iter()
        .rev()
        .map(|&d| s.time(d))
        .find(|t| *t < t1 - 0.001)
        .unwrap_or(t0);
    let first_b = db
        .iter()
        .map(|&d| s.time(d))
        .find(|t| (t - t1).abs() <= PIN_REACH)
        .unwrap_or(t1);
    last_a.min(first_b - 0.001)
}

/// Every detection with the track and identity it was given to, in time order.
pub fn assignments(frames: &[Frame], aspect: f64, settings: &Settings) -> Vec<Assignment> {
    let s = identify(frames, aspect, settings);
    let mut all = vec![];
    for (identity, chain) in s.identities.iter().enumerate() {
        for &track in chain {
            all.extend(s.tracks[track].iter().map(|&d| Assignment {
                time: s.time(d),
                track,
                identity,
                person: s.person(d).clone(),
            }));
        }
    }
    all.sort_by(|a, b| a.time.total_cmp(&b.time));
    all
}

/// Every climb in the analysed frames, by anyone, in time order.
pub fn climbs(frames: &[Frame], aspect: f64, settings: &Settings) -> Vec<Climb> {
    let s = identify(frames, aspect, settings);
    let mut found = vec![];
    for id in 0..s.identities.len() {
        let ds = s.detections(id);
        if ds.len() < 5 {
            continue;
        }
        let time = |i: usize| s.time(ds[i]);
        let up: Vec<bool> = ds
            .iter()
            .map(|&d| !s.ground.is_standing(s.person(d)))
            .collect();
        let mut runs: Vec<(usize, usize)> = vec![];
        for i in 0..ds.len() {
            // Majority over five detections, so one odd box does not split a climb.
            let near = &up[i.saturating_sub(2)..=(i + 2).min(up.len() - 1)];
            if near.iter().filter(|u| **u).count() * 2 <= near.len() {
                continue;
            }
            match runs.last_mut() {
                Some(r) if i == r.1 + 1 || time(i) - time(r.1) < 5. => r.1 = i,
                _ => runs.push((i, i)),
            }
        }
        for (mut a, mut b) in runs {
            // A few detections long after (or before) the rest are not part of the climb.
            let jump = |k: usize| time(k) - time(k - 1) > 15.;
            while let Some(k) = ((a + 1).max(b.saturating_sub(4))..=b)
                .rev()
                .find(|&k| jump(k))
            {
                b = k - 1
            }
            while let Some(k) = (a + 1..=b.min(a + 5)).find(|&k| jump(k)) {
                a = k
            }
            if b <= a {
                continue;
            }
            let (start, end) = (time(a), time(b));
            let people: Vec<&Person> = ds[a..=b].iter().map(|&d| s.person(d)).collect();
            let h = middle(people.iter().map(|p| height(p)).collect());
            let mut feet: Vec<f64> = people.iter().map(|p| bottom(p)).collect();
            feet.sort_by(f64::total_cmp);
            let (top, low) = (feet[feet.len() * 9 / 10], feet[0]);
            // Someone standing far back can look "off the ground"; a climber also moves up or down the wall.
            // Feet above the horizon cannot be on the ground at all.
            let high = s.ground.fitted && feet[feet.len() / 2] > s.ground.horizon + 0.5 * h;
            if end - start < 10. || !(high || top - low > 1.2 * h) {
                continue;
            }
            // The person's own track, with a little of the ground on both sides.
            let samples = ds
                .iter()
                .filter(|&&d| s.time(d) >= start - 3. && s.time(d) <= end + 3.)
                .map(|&d| s.person(d).sample(s.time(d)))
                .collect();
            found.push(Climb {
                id: crate::project::new_id(),
                start,
                end,
                samples,
            });
        }
    }
    found.sort_by(|a, b| a.start.total_cmp(&b.start));
    found
}

/// Two complete bodies (shoulders and hips all visible) in different places are two people, however much their
/// boxes overlap: one climber right below another, for example.
fn two_bodies(a: &Person, b: &Person, aspect: f64) -> bool {
    let whole = |p: &Person| {
        [5, 6, 11, 12]
            .iter()
            .all(|&i| p.keypoints.get(i).is_some_and(|k| k[2] > 0.5))
    };
    if !whole(a) || !whole(b) {
        return false;
    }
    let (Some(ta), Some(tb)) = (a.torso(), b.torso()) else {
        return false;
    };
    ((ta[0] - tb[0]) * aspect).hypot(ta[1] - tb[1]) > 0.35 * height(a).min(height(b))
}

/// The detector sometimes adds a second, partial box inside a person's box. Two boxes at once would read as two
/// people and split the climber's identity, so a box mostly inside a higher-scoring one is dropped.
fn without_partial_boxes(frame: &Frame, aspect: f64, settings: &Settings) -> Frame {
    let share =
        |a: &Rect, b: &Rect| shared(a, b) / (a[1][0] * a[1][1]).min(b[1][0] * b[1][1]).max(1e-9);
    let mut people: Vec<&Person> = frame
        .people
        .iter()
        .filter(|p| p.score >= settings.min_score && !p.found_by_second_look())
        .collect();
    people.sort_by(|a, b| b.score.total_cmp(&a.score));
    let mut keep: Vec<Person> = vec![];
    for p in people {
        if keep
            .iter()
            .all(|k| share(&p.rect, &k.rect) < 0.7 || two_bodies(p, k, aspect))
        {
            keep.push(p.clone())
        }
    }
    Frame {
        time: frame.time,
        people: keep,
    }
}

#[derive(Clone, Copy)]
struct Pose {
    x: f64,
    y: f64,
    h: f64,
    usual: f64,
}

/// Body size in the picture: the longer side of the box, so someone hanging sideways keeps their size.
fn span(p: &Person, aspect: f64) -> f64 {
    height(p).max(width(p) * aspect)
}
fn pose(p: &Person, aspect: f64) -> Pose {
    let a = p.anchor();
    Pose {
        x: a[0],
        y: a[1],
        h: span(p, aspect),
        usual: 0.,
    }
}

/// Normalised distance between two poses `dt` seconds apart; 1 is the edge of plausible. `fall` widens only the
/// downward limit (a fall drops a climber several body heights in a second).
fn motion(a: &Pose, b: &Pose, dt: f64, fall: f64, aspect: f64) -> f64 {
    let h = a.h.max(b.h).max(0.02);
    let (dx, dy) = ((b.x - a.x) * aspect / h, (b.y - a.y) / h);
    let sideways = 0.4 + (0.25 * dt).min(0.8); // little, and it saturates
    let vertical = 0.4
        + if dy > 0. {
            (0.35 * dt).min(2.)
        } else {
            1.2 * dt * fall
        }; // up: slow; down (lowering, falls): fast
    (dx / sideways).hypot(dy / vertical)
}

/// Where a track may be cut and later joined again: last detection before the cut → first one after it.
type Cuts = HashMap<usize, usize>;
fn key(d: Det) -> usize {
    d.f * 1000 + d.i
}

/// Tells everyone in the clip apart (steps 1 and 2).
fn identify(raw: &[Frame], aspect: f64, settings: &Settings) -> Solution {
    let mut frames: Vec<Frame> = raw
        .iter()
        .map(|f| without_partial_boxes(f, aspect, settings))
        .collect();
    let (tracks, contested) = tracklets(&mut frames, aspect, settings);
    let (tracks, cuts) = cut_mixups(&frames, tracks, &contested, aspect);
    let tracks = merge_interleaved(&frames, tracks, aspect);
    let ground = Ground::fit(frames.iter().flat_map(|f| &f.people));
    let identities = join(&frames, &tracks, &cuts, &ground, aspect, settings);
    Solution {
        frames,
        tracks,
        identities,
        ground,
    }
}

/// Tracklets: a strict match, or a relaxed one at a higher cost. There a track may drop much further (a fall) and
/// its box may shrink a lot (a partial detection), but never grow or move further sideways, so a track cannot run
/// from a climber down onto a bigger person on the ground. Everyone in a frame is matched together, so a track
/// cannot take the detection that another track needs just because that pair happened to be the cheapest one.
///
/// Also returns the detections that two people's tracks both fit, right after both were seen.
fn tracklets(
    frames: &mut [Frame],
    aspect: f64,
    settings: &Settings,
) -> (Vec<Vec<Det>>, HashSet<usize>) {
    let mut tracks: Vec<Vec<Det>> = vec![];
    let mut looks: Vec<Vec<f32>> = vec![]; // running average of each track's clothing colours
    let mut active: Vec<usize> = vec![];
    let mut contested = HashSet::new();
    for f in 0..frames.len() {
        let (now, people) = (frames[f].time, frames[f].people.len());
        let last_of =
            |tracks: &[Vec<Det>], t: usize| *tracks[t].last().expect("tracks are never empty");
        let (mut used_tracks, mut used) = (vec![], HashSet::new());
        if people > 0 && !active.is_empty() {
            const UNMATCHED: f64 = 1.;
            let size = active.len() + people;
            let mut cost = vec![vec![1e6; size]; size];
            for (row, &t) in active.iter().enumerate() {
                cost[row][people + row] = UNMATCHED;
                let d = last_of(&tracks, t);
                let (last, dt) = (&frames[d.f].people[d.i], now - frames[d.f].time);
                let mut from = pose(last, aspect);
                // Size: the largest recent box. Partial boxes (arms up, legs hidden) are only ever smaller.
                from.h = tracks[t]
                    .iter()
                    .rev()
                    .take(5)
                    .map(|d| span(&frames[d.f].people[d.i], aspect))
                    .fold(0., f64::max);
                for (j, p) in frames[f].people.iter().enumerate() {
                    let to = pose(p, aspect);
                    let (growth, limit) = (to.h / from.h.max(1e-3), 1.45 + 0.05 * dt);
                    let h = from.h.max(to.h).max(0.02);
                    for (fall, shrink, extra) in [(1., 1., 0.), (2.5, 1.6, 0.3)] {
                        let m = motion(&from, &to, dt, fall, aspect);
                        if m >= 1. || growth <= 1. / (limit * shrink) || growth >= limit {
                            continue;
                        }
                        let colour = (last.colour_distance(&p.signature)
                            + p.colour_distance(&looks[t]))
                            as f64
                            / 2.;
                        // A missed climber must not "fall" onto somebody standing below in other clothes.
                        if ((to.x - from.x) * aspect).hypot(to.y - from.y) / h > 0.8 && colour > 0.5
                        {
                            continue;
                        }
                        // A rope stops a fall after a few body heights. Further down is somebody else, or the
                        // climber after a long descent, which the join step decides with more evidence.
                        if (from.y - to.y) / h > 3.5 {
                            continue;
                        }
                        cost[row][j] = cost[row][j].min(m + colour + extra);
                    }
                }
            }
            // A box where somebody was a moment ago is theirs, not that of somebody who would have to come from more than a
            // body height away. Without this, leaving a missed climber unmatched can cost more than moving everybody on by
            // one person.
            for j in 0..people {
                let to = pose(&frames[f].people[j], aspect);
                // Body heights between the box and where each track was last seen.
                let away: Vec<f64> = active
                    .iter()
                    .map(|&t| {
                        let d = last_of(&tracks, t);
                        let from = pose(&frames[d.f].people[d.i], aspect);
                        ((to.x - from.x) * aspect).hypot(to.y - from.y) / from.h.max(to.h).max(0.02)
                    })
                    .collect();
                let owned = active.iter().enumerate().any(|(row, &t)| {
                    tracks[t].len() >= 3
                        && now - frames[last_of(&tracks, t).f].time < 1.5
                        && away[row] < 0.25
                        && cost[row][j] < 0.5
                });
                if owned {
                    for (row, away) in away.iter().enumerate() {
                        if *away > 1. {
                            cost[row][j] = 1e6
                        }
                    }
                }
            }
            for j in 0..people {
                cost[active.len() + j][j] = UNMATCHED;
                for row in 0..active.len() {
                    cost[active.len() + j][people + row] = 0.
                }
            }
            let matched = hungarian(&cost);
            for (row, &t) in active.iter().enumerate() {
                let j = matched[row];
                if j >= people || cost[row][j] >= 1e5 {
                    continue;
                }
                let recent = |t: usize| f - last_of(&tracks, t).f <= 2;
                // Another track fits this box too and got nothing, although it was seen next to this one a moment ago.
                if tracks[t].len() >= 5
                    && active.iter().enumerate().any(|(other, &u)| {
                        u != t
                            && matched[other] >= people
                            && cost[other][j] < UNMATCHED
                            && tracks[u].len() >= 3
                            && recent(u)
                            && recent(t)
                    })
                {
                    contested.insert(key(Det { f, i: j }));
                }
                used_tracks.push(t);
                used.insert(j);
                tracks[t].push(Det { f, i: j });
                let seen = &frames[f].people[j].signature;
                if looks[t].len() == seen.len() {
                    looks[t]
                        .iter_mut()
                        .zip(seen)
                        .for_each(|(a, b)| *a = 0.85 * *a + 0.15 * b);
                } else if !seen.is_empty() {
                    looks[t] = seen.clone()
                }
            }
        }
        // The detector sometimes returns one person as two partial boxes (upper and lower body). A leftover box that
        // lines up with a tracked person and fits inside that person's usual height is part of them: grow their box
        // to cover both instead of starting a second person.
        for j in 0..people {
            if used.contains(&j) {
                continue;
            }
            for &t in &used_tracks {
                if tracks[t].len() < 2 {
                    continue;
                }
                let i = last_of(&tracks, t).i;
                let (b, q) = (&frames[f].people[j], &frames[f].people[i]);
                let usual = tracks[t]
                    .iter()
                    .rev()
                    .skip(1)
                    .take(5)
                    .map(|d| height(&frames[d.f].people[d.i]))
                    .fold(0., f64::max);
                let beside = (b.rect[0][0] + width(b)).min(q.rect[0][0] + width(q))
                    - b.rect[0][0].max(q.rect[0][0]);
                let both = joined(&b.rect, &q.rect);
                if beside >= 0.5 * width(b).min(width(q))
                    && both[1][1] <= 1.25 * usual
                    && height(b) < 0.8 * usual
                    && !two_bodies(b, q, aspect)
                {
                    frames[f].people[i].rect = both;
                    used.insert(j);
                    break;
                }
            }
        }
        for j in (0..people).filter(|j| !used.contains(j)) {
            active.push(tracks.len());
            tracks.push(vec![Det { f, i: j }]);
            looks.push(frames[f].people[j].signature.clone());
        }
        active.retain(|&t| now - frames[last_of(&tracks, t).f].time <= settings.coast);
    }
    (tracks, contested)
}

/// Where two people pass close to each other a track can change from one to the other. If a track's colours before
/// and after such a moment differ, it is cut there, and the join step decides who is who.
fn cut_mixups(
    frames: &[Frame],
    mut tracks: Vec<Vec<Det>>,
    contested: &HashSet<usize>,
    aspect: f64,
) -> (Vec<Vec<Det>>, Cuts) {
    let person = |d: Det| &frames[d.f].people[d.i];
    let colour_step = |t: &[Det], k: usize| -> (f32, f32) {
        let (a, b) = (&t[k.saturating_sub(8)..k], &t[k..t.len().min(k + 8)]);
        let spread = |x: &[Det]| {
            middle32(
                x.iter()
                    .enumerate()
                    .flat_map(|(i, &p)| {
                        x[i + 1..]
                            .iter()
                            .map(move |&q| person(p).colour_distance(&person(q).signature))
                    })
                    .collect(),
            )
        };
        let between = middle32(
            a.iter()
                .flat_map(|&p| {
                    b.iter()
                        .map(move |&q| person(p).colour_distance(&person(q).signature))
                })
                .collect(),
        );
        (between, spread(a).max(spread(b)))
    };
    let company = |d: &Det| {
        let p = pose(person(*d), aspect);
        frames[d.f].people.iter().enumerate().any(|(j, q)| {
            let q = pose(q, aspect);
            j != d.i && ((p.x - q.x) * aspect).hypot(p.y - q.y) < 1.6 * p.h.max(q.h)
        })
    };
    let mut cuts = Cuts::new();
    let mut pieces = vec![];
    for track in &mut tracks {
        let mut cut = |track: &mut Vec<Det>, k: usize| {
            cuts.insert(key(track[k - 1]), key(track[k]));
            pieces.push(track.split_off(k));
        };
        // Two people became one box: whose it is shows only later, so the join step decides that too.
        while let Some(k) = (5..track.len().saturating_sub(2))
            .rev()
            .find(|&k| contested.contains(&key(track[k])))
        {
            cut(track, k)
        }
        while track.len() >= 10 {
            let mut best: Option<(f32, usize)> = None;
            for k in 5..=track.len() - 5 {
                if !track[k - 4..track.len().min(k + 4)].iter().any(company) {
                    continue;
                }
                let (between, within) = colour_step(track, k);
                if between > 0.36
                    && between > within + 0.1
                    && best.is_none_or(|b| between - within > b.0)
                {
                    best = Some((between - within, k))
                }
            }
            // Cut the later part first; the loop then looks at the earlier part again.
            let Some((_, k)) = best else { break };
            cut(track, k);
        }
    }
    tracks.extend(pieces);
    (tracks, cuts)
}

/// Two tracks that take turns on one person (overlapping in time, never in the same frame, every step between them
/// plausible) are one person: merge them, or the join step would see two people at once.
fn merge_interleaved(frames: &[Frame], mut tracks: Vec<Vec<Det>>, aspect: f64) -> Vec<Vec<Det>> {
    let together = |a: &[Det], b: &[Det]| -> Option<Vec<Det>> {
        let (low, high) = (a[0].f.max(b[0].f), a[a.len() - 1].f.min(b[b.len() - 1].f));
        if low > high {
            return None;
        }
        let mut all = [a, b].concat();
        all.sort_by_key(|d| d.f);
        if all.windows(2).any(|w| w[0].f == w[1].f) {
            return None;
        }
        let plausible = all
            .windows(2)
            .filter(|w| w[0].f + 3 >= low && w[0].f <= high + 3)
            .all(|w| {
                let at = |d: Det| pose(&frames[d.f].people[d.i], aspect);
                let (p, q) = (at(w[0]), at(w[1]));
                let growth = q.h / p.h.max(1e-3);
                motion(
                    &p,
                    &q,
                    frames[w[1].f].time - frames[w[0].f].time,
                    2.5,
                    aspect,
                ) < 1.
                    && (1. / 2.3..=2.3).contains(&growth)
            });
        plausible.then_some(all)
    };
    loop {
        let mut merged = false;
        for a in 0..tracks.len() {
            for b in a + 1..tracks.len() {
                if tracks[a].is_empty() || tracks[b].is_empty() {
                    continue;
                }
                if let Some(all) = together(&tracks[a], &tracks[b]) {
                    tracks[a] = all;
                    tracks[b].clear();
                    merged = true;
                }
            }
        }
        if !merged {
            break;
        }
    }
    tracks.retain(|t| !t.is_empty());
    tracks
}

/// Joins tracks of the same person, solved for everyone at once. Returns the tracks of each person in time order.
fn join(
    frames: &[Frame],
    tracks: &[Vec<Det>],
    cuts: &Cuts,
    ground: &Ground,
    aspect: f64,
    settings: &Settings,
) -> Vec<Vec<usize>> {
    let n = tracks.len();
    let person = |d: &Det| &frames[d.f].people[d.i];
    let endpoint = |ds: &[Det]| {
        let poses: Vec<Pose> = ds.iter().map(|d| pose(person(d), aspect)).collect();
        let mid = |get: fn(&Pose) -> f64| middle(poses.iter().map(get).collect());
        Pose {
            x: mid(|p| p.x),
            y: mid(|p| p.y),
            h: poses.iter().map(|p| p.h).fold(0., f64::max),
            usual: mid(|p| p.h),
        }
    };
    let ends: Vec<Pose> = tracks
        .iter()
        .map(|t| endpoint(&t[t.len().saturating_sub(5)..]))
        .collect();
    let starts: Vec<Pose> = tracks
        .iter()
        .map(|t| endpoint(&t[..t.len().min(5)]))
        .collect();
    // The cost, and whether it is the same spot high on the wall.
    let join_cost = |a: usize, b: usize, longest: f64| -> Option<(f64, bool)> {
        let (last, first) = (tracks[a][tracks[a].len() - 1], tracks[b][0]);
        let dt = frames[first.f].time - frames[last.f].time;
        if dt <= 0. || dt > settings.max_gap {
            return None;
        }
        let m = motion(&ends[a], &starts[b], dt, 1., aspect);
        let cut = cuts.get(&key(last)) == Some(&key(first));
        // Largest and median box: one box around two people must not make the size look wrong.
        let limit = 1.45 + 0.05 * dt.min(10.);
        let fits = |p: f64, q: f64| {
            let r = q / p.max(1e-3);
            r > 1. / limit && r < limit
        };
        let size = fits(ends[a].h, starts[b].h) || fits(ends[a].usual, starts[b].usual);
        if !cut && (m >= 1. || !size) {
            return None;
        }
        let after = &tracks[b][..tracks[b].len().min(6)];
        let colour = middle32(
            tracks[a][tracks[a].len().saturating_sub(6)..]
                .iter()
                .flat_map(|x| {
                    after
                        .iter()
                        .map(move |y| person(x).colour_distance(&person(y).signature))
                })
                .collect(),
        );
        // The two sides of a cut go back together when nobody else fits better: light changes colours too.
        if cut {
            return Some((
                (m + 4. * colour as f64).min(2. * settings.end_cost - 0.2),
                false,
            ));
        }
        // High on the wall nobody else can take a climber's place within half a minute, so there the same spot is better
        // evidence than the colours: people take their shirt off, or turn around.
        let (from, to) = (&ends[a], &starts[b]);
        let moved = ((to.x - from.x) * aspect).hypot(to.y - from.y) / from.h.max(to.h).max(0.02);
        if dt <= longest
            && moved < 0.4
            && colour <= 0.7
            && ground.is_high(person(&last))
            && ground.is_high(person(&first))
        {
            return Some((
                (m + 4. * colour as f64).min(2. * settings.end_cost - 0.2),
                true,
            ));
        }
        // A near-perfect match in position right after the gap allows a little more change of colour.
        let near = if dt < 8. && m < 0.5 { 0.08 } else { 0. };
        (colour <= settings.max_colour + near).then(|| (m + 4. * colour as f64 + 0.02 * dt, false))
    };
    const NEVER: f64 = 1e9;
    let mut cost = vec![vec![NEVER; 2 * n]; 2 * n];
    for a in 0..n {
        cost[a][n + a] = settings.end_cost;
        cost[n + a][a] = settings.end_cost;
        for b in 0..n {
            cost[n + a][n + b] = 0.;
            if a != b
                && let Some((c, _)) = join_cost(a, b, 15.)
            {
                cost[a][b] = c
            }
        }
    }
    let matched = hungarian(&cost);
    let mut next: Vec<Option<usize>> = (0..n)
        .map(|a| Some(matched[a]).filter(|&b| b < n && cost[a][b] < NEVER))
        .collect();
    let mut followed: HashSet<usize> = next.iter().flatten().copied().collect();
    // Someone who leans out of sight high on the wall can be gone for longer. Those pieces are joined afterwards, the
    // shortest gap first, so that a stray piece cannot break a climb that is already whole.
    let starts_at = |t: usize| frames[tracks[t][0].f].time;
    let ends_at = |t: usize| frames[tracks[t][tracks[t].len() - 1].f].time;
    let mut gaps: Vec<(f64, usize, usize, f64)> = vec![];
    for b in (0..n).filter(|b| !followed.contains(b)) {
        for a in (0..n).filter(|&a| a != b) {
            if let Some((c, true)) = join_cost(a, b, 30.) {
                gaps.push((starts_at(b) - ends_at(a), a, b, c))
            }
        }
    }
    gaps.sort_by(|a, b| a.0.total_cmp(&b.0));
    for (_, a, b, c) in gaps {
        if followed.contains(&b) {
            continue;
        }
        if let Some(old) = next[a] {
            let last = std::iter::successors(Some(b), |&t| next[t])
                .last()
                .unwrap_or(b);
            if ends_at(last) < starts_at(old) {
                // It fits into the gap.
                next[last] = Some(old);
            } else if c < cost[a][old] {
                followed.remove(&old);
            } else {
                continue;
            }
        }
        next[a] = Some(b);
        followed.insert(b);
    }
    (0..n)
        .filter(|t| !followed.contains(t))
        .map(|t| std::iter::successors(Some(t), |&t| next[t]).collect())
        .collect()
}

/// Minimum-cost assignment (Hungarian algorithm with potentials), O(n³). Returns the column for each row.
fn hungarian(cost: &[Vec<f64>]) -> Vec<usize> {
    let n = cost.len();
    let (mut u, mut v) = (vec![0.; n + 1], vec![0.; n + 1]);
    let (mut row_of, mut way) = (vec![0; n + 1], vec![0; n + 1]);
    for i in 1..=n {
        row_of[0] = i;
        let mut j0 = 0;
        let (mut least, mut used) = (vec![f64::INFINITY; n + 1], vec![false; n + 1]);
        loop {
            used[j0] = true;
            let (i0, mut delta, mut j1) = (row_of[j0], f64::INFINITY, 0);
            for j in 1..=n {
                if used[j] {
                    continue;
                }
                let reduced = cost[i0 - 1][j - 1] - u[i0] - v[j];
                if reduced < least[j] {
                    least[j] = reduced;
                    way[j] = j0
                }
                if least[j] < delta {
                    delta = least[j];
                    j1 = j
                }
            }
            for j in 0..=n {
                if used[j] {
                    u[row_of[j]] += delta;
                    v[j] -= delta
                } else {
                    least[j] -= delta
                }
            }
            j0 = j1;
            if row_of[j0] == 0 {
                break;
            }
        }
        while j0 != 0 {
            row_of[j0] = row_of[way[j0]];
            j0 = way[j0];
        }
    }
    let mut result = vec![0; n];
    for j in 1..=n {
        result[row_of[j] - 1] = j - 1
    }
    result
}

/// Where people standing on the ground appear: feet height → expected body height in the picture.
#[derive(Clone, Debug, Default)]
struct Ground {
    /// Feet above the horizon cannot be on the ground.
    horizon: f64,
    /// Picture height of a standing person per unit of distance below the horizon.
    k: f64,
    /// Fallback when no perspective fit is possible: feet below this are on the ground.
    flat: f64,
    fitted: bool,
}

impl Ground {
    fn is_standing(&self, p: &Person) -> bool {
        let (feet, h) = (bottom(p), height(p));
        if !self.fitted {
            return (feet - self.flat) / h.max(0.02) < 0.5;
        }
        if feet >= self.horizon {
            return false;
        }
        let expected = self.k * (self.horizon - feet);
        (h - expected).abs() < 0.35 * expected || feet < self.flat + 0.02
    }

    /// Too far up for anybody to get there from the ground in a few seconds.
    fn is_high(&self, p: &Person) -> bool {
        !self.is_standing(p) && bottom(p) - self.flat > 2. * height(p)
    }

    /// Robust line fit of height against feet position over the lowest people in the clip.
    fn fit<'a>(people: impl Iterator<Item = &'a Person>) -> Self {
        let mut ground = Self::default();
        // Feet below the picture's bottom edge are not visible, so those people say nothing about the ground.
        let points: Vec<(f64, f64)> = people
            .filter(|p| p.score > 0.6 && height(p) > 0.03 && bottom(p) > 0.012)
            .map(|p| (bottom(p), height(p)))
            .collect();
        if points.len() < 20 {
            return ground;
        }
        let mut feet: Vec<f64> = points.iter().map(|p| p.0).collect();
        feet.sort_by(f64::total_cmp);
        ground.flat = feet[points.len() / 20];
        // People standing on the ground are the lower part of the feet distribution.
        let mut sample: Vec<(f64, f64)> = points
            .iter()
            .copied()
            .filter(|p| p.0 <= feet[points.len() * 2 / 5])
            .collect();
        for _ in 0..4 {
            if sample.len() < 10 {
                return ground;
            }
            // Least squares h = a + b·feet.
            let n = sample.len() as f64;
            let (my, mh) = (
                sample.iter().map(|p| p.0).sum::<f64>() / n,
                sample.iter().map(|p| p.1).sum::<f64>() / n,
            );
            let sxy: f64 = sample.iter().map(|p| (p.0 - my) * (p.1 - mh)).sum();
            let sxx: f64 = sample.iter().map(|p| (p.0 - my) * (p.0 - my)).sum();
            if sxx <= 1e-6 {
                return ground;
            }
            let b = sxy / sxx;
            let a = mh - b * my;
            if b >= 0. {
                return ground;
            } // further away must look smaller
            ground.k = -b;
            ground.horizon = a / -b;
            ground.fitted = true;
            // Drop the worst outliers (climbers low on the wall, partial boxes) and refit.
            sample.retain(|p| (p.1 - (a + b * p.0)).abs() < 0.3 * (a + b * p.0).max(0.02));
        }
        ground
    }
}

/// Made-up climbs, one frame per second, in a vertical 9:16 picture.
#[cfg(test)]
mod tests {
    use super::*;

    const ASPECT: f64 = 9. / 16.;
    const RED: usize = 0;
    const BLUE: usize = 7;
    const GREEN: usize = 4;

    fn clothes(bin: usize) -> Vec<f32> {
        (0..16).map(|i| if i == bin { 1. } else { 0. }).collect()
    }

    /// A detection with a plausible body: `x` is the centre, `feet` the bottom of the box.
    fn person(x: f64, feet: f64, colour: usize) -> Person {
        let joint = |dx: f64, up: f64| [(x + dx) as f32, (feet + up * 0.1) as f32, 0.9];
        let mut keypoints = vec![joint(0., 0.95); 5];
        for up in [0.8, 0.65, 0.55, 0.5, 0.25, 0.02] {
            keypoints.extend([joint(0.02, up), joint(-0.02, up)])
        }
        Person {
            rect: [[x - 0.04, feet], [0.08, 0.1]],
            score: 0.9,
            keypoints,
            signature: clothes(colour),
            second_look: None,
        }
    }
    fn climber(t: usize) -> Person {
        person(0.5, 0.1 + 0.015 * t as f64, RED)
    }
    fn belayer() -> Person {
        person(0.6, 0.05, BLUE)
    }
    fn pin(t: usize, p: &Person) -> Pin {
        Pin {
            time: t as f64,
            rect: p.rect,
        }
    }
    fn clip(seconds: usize, people: impl Fn(usize) -> Vec<Person>) -> Vec<Frame> {
        (0..seconds)
            .map(|t| Frame {
                time: t as f64,
                people: people(t),
            })
            .collect()
    }
    fn follow(frames: &[Frame], pins: &[Pin]) -> Vec<Option<Rect>> {
        solve(frames, pins, ASPECT, &Settings::default())
            .into_iter()
            .map(|s| s.rect)
            .collect()
    }

    /// A climber is missed for a few seconds, and right then somebody steps in beside the person standing below. Matching
    /// everybody to the next person down would be cheaper than leaving the climber unmatched.
    #[test]
    fn a_missed_climber_does_not_take_the_place_of_someone_below() {
        let high = || person(0.5, 0.42, RED);
        let low = || person(0.52, 0.15, RED);
        let frames = clip(40, |t| match t {
            0..=19 => vec![high(), low()],
            20..=21 => vec![low()],
            22 => vec![low(), person(0.55, 0.04, RED)],
            _ => vec![high(), low()],
        });
        let path = follow(&frames, &[pin(5, &high())]);
        for (t, rect) in path.iter().enumerate() {
            if let Some(r) = rect {
                assert!(r[0][1] > 0.35, "on the other person at {t}")
            }
        }
        assert!(path[30].is_some());
    }

    #[test]
    fn follows_the_climber_and_not_the_belayer() {
        let frames = clip(40, |t| vec![belayer(), climber(t)]);
        for (t, rect) in follow(&frames, &[pin(0, &climber(0))])
            .into_iter()
            .enumerate()
        {
            assert_eq!(rect, Some(climber(t).rect), "at {t} s")
        }
    }

    #[test]
    fn does_not_take_the_belayer_while_the_climber_is_missed() {
        let missed = 15..22;
        let frames = clip(40, |t| {
            if missed.contains(&t) {
                vec![belayer()]
            } else {
                vec![belayer(), climber(t)]
            }
        });
        for (t, rect) in follow(&frames, &[pin(0, &climber(0))])
            .into_iter()
            .enumerate()
        {
            assert_eq!(
                rect,
                (!missed.contains(&t)).then(|| climber(t).rect),
                "at {t} s"
            );
        }
    }

    #[test]
    fn stays_with_the_climber_when_the_belayer_comes_to_the_wall() {
        let frames = clip(40, |t| {
            vec![
                climber(t),
                person((0.9 - 0.02 * t as f64).max(0.5), 0.05, BLUE),
            ]
        });
        for (t, rect) in follow(&frames, &[pin(0, &climber(0))])
            .into_iter()
            .enumerate()
        {
            assert_eq!(rect, Some(climber(t).rect), "at {t} s")
        }
    }

    #[test]
    fn a_climber_who_disappears_high_up_does_not_become_somebody_on_the_ground() {
        // Same clothes, five body heights further down, two seconds later: slow enough for a fall, but a rope stops that.
        let frames = clip(24, |t| match t {
            0..20 => vec![person(0.5, 0.6 + 0.01 * t as f64, RED)],
            20 => vec![],
            _ => vec![person(0.5, 0.29, RED)],
        });
        let all = assignments(&frames, ASPECT, &Settings::default());
        let track = |t: f64| all.iter().find(|a| a.time == t).unwrap().track;
        assert_ne!(track(19.), track(21.));
    }

    #[test]
    fn follows_a_short_fall() {
        // Falls two body heights at 12 s.
        let frames = clip(20, |t| {
            vec![
                person(0.5, if t < 12 { 0.3 + 0.02 * t as f64 } else { 0.32 }, RED),
                belayer(),
            ]
        });
        for (t, rect) in follow(&frames, &[pin(0, &frames[0].people[0])])
            .into_iter()
            .enumerate()
        {
            assert_eq!(rect, Some(frames[t].people[0].rect), "at {t} s");
        }
    }

    #[test]
    fn a_second_look_fills_a_gap_but_never_becomes_a_person_of_its_own() {
        let frames = clip(30, |t| {
            vec![Person {
                second_look: (t == 10 || t == 11).then_some(true),
                ..climber(t)
            }]
        });
        assert!(
            follow(&frames, &[pin(0, &climber(0))])
                .iter()
                .all(Option::is_some)
        );
        assert!(
            assignments(&frames, ASPECT, &Settings::default())
                .iter()
                .all(|a| !a.person.found_by_second_look())
        );
    }

    #[test]
    fn a_correction_changes_who_is_followed() {
        let other = |t: usize| person(0.2, 0.1 + 0.015 * t as f64, GREEN);
        let frames = clip(40, |t| vec![climber(t), other(t)]);
        let track = follow(&frames, &[pin(0, &climber(0)), pin(30, &other(30))]);
        assert_eq!(track[5], Some(climber(5).rect));
        assert_eq!(track[30], Some(other(30).rect));
        assert_eq!(track[39], Some(other(39).rect));
    }

    #[test]
    fn moves_on_to_the_next_climber_only_when_asked() {
        let second = |t: usize| person(0.3, 0.25 + 0.015 * (t as f64 - 45.), GREEN);
        let frames = clip(80, |t| match t {
            0..35 => vec![belayer(), climber(t)],
            35..45 => vec![belayer()],
            _ => vec![belayer(), second(t)],
        });
        let pins = [pin(0, &climber(0))];
        assert_eq!(follow(&frames, &pins)[70], None);
        let next = solve(
            &frames,
            &pins,
            ASPECT,
            &Settings {
                follow_next: true,
                ..Default::default()
            },
        );
        assert_eq!(next[70].rect, Some(second(70).rect));
    }

    /// Nobody is seen from 20 to 30 s; afterwards somebody in other clothes is `feet` above the bottom.
    fn after_a_gap(feet: f64) -> Option<Rect> {
        // Clothes that are half the same: a shirt taken off, shorts kept on.
        let half: Vec<f32> = clothes(RED)
            .iter()
            .zip(clothes(GREEN))
            .map(|(a, b)| (a + b) / 2.)
            .collect();
        let frames = clip(50, |t| match t {
            0..20 => vec![belayer(), person(0.5, feet, RED)],
            20..30 => vec![belayer()],
            _ => vec![
                belayer(),
                Person {
                    signature: half.clone(),
                    ..person(0.5, feet, GREEN)
                },
            ],
        });
        follow(&frames, &[pin(0, &frames[0].people[1])])[45]
    }

    #[test]
    fn a_climber_who_takes_their_shirt_off_high_on_the_wall_stays_the_same_person() {
        assert!(after_a_gap(0.6).is_some());
    }

    #[test]
    fn a_climber_who_leans_out_of_sight_for_long_is_found_again_at_the_same_spot() {
        let high = |colour| person(0.5, 0.6, colour);
        let half: Vec<f32> = clothes(RED)
            .iter()
            .zip(clothes(GREEN))
            .map(|(a, b)| (a + b) / 2.)
            .collect();
        // Somebody in similar colours walks by below just after they are seen again.
        let similar: Vec<f32> = clothes(RED)
            .iter()
            .zip(clothes(BLUE))
            .map(|(a, b)| a * 0.65 + b * 0.35)
            .collect();
        let frames = clip(70, |t| match t {
            0..20 => vec![belayer(), high(RED)],
            20..40 => vec![belayer()],
            _ => {
                let mut people = vec![
                    belayer(),
                    Person {
                        signature: half.clone(),
                        ..high(GREEN)
                    },
                ];
                if t > 41 {
                    people.push(Person {
                        signature: similar.clone(),
                        ..person(0.3, 0.05, RED)
                    })
                }
                people
            }
        });
        let track = follow(&frames, &[pin(0, &frames[0].people[1])]);
        for t in 40..70 {
            assert_eq!(track[t], Some(high(RED).rect), "at {t} s")
        }
    }

    #[test]
    fn near_the_ground_other_clothes_mean_another_person() {
        assert_eq!(after_a_gap(0.1), None);
    }

    #[test]
    fn nothing_to_follow_gives_no_boxes() {
        assert!(follow(&[], &[]).is_empty());
        assert_eq!(follow(&clip(1, |_| vec![]), &[]), [None]);
    }
}
