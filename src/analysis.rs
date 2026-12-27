//! Follows climbers through a clip in two steps: the pose model finds every person in the analysed frames, then
//! `identity` follows the selected person. Where that person was missed, a zoomed second look tries again.

use crate::{
    convert::{Bgra, Region, convert},
    detect::{Detector, Engine, Frame, Input, Person, overlap},
    framing::Sample,
    identity::{self, MIN_SCORE, Pin, Settings},
    source::{Info, Source},
};
use ort::environment::Environment;
use parking_lot::Mutex;
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
    },
};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Detail {
    /// Every keyframe, at most two a second.
    #[default]
    Fast,
    /// 20 frames a second, enough to follow arms and legs.
    Precise,
}

/// Lets long work report how far it is (0 to 1) and be stopped.
#[derive(Clone)]
pub struct Control {
    pub progress: Arc<dyn Fn(f64) + Send + Sync>,
    pub stop: Arc<AtomicBool>,
}
impl Default for Control {
    fn default() -> Self {
        Self {
            progress: Arc::new(|_| {}),
            stop: Arc::default(),
        }
    }
}
impl Control {
    fn stopped(&self) -> bool {
        self.stop.load(Relaxed)
    }
}

pub struct Followed {
    /// One for every analysed frame.
    pub samples: Vec<Sample>,
    /// Everyone found, with what the second look added.
    pub frames: Vec<Frame>,
    /// Why the second look could not be taken, if it failed. The track is complete apart from that.
    pub problem: Option<String>,
}

/// Seconds of video that one reader takes at a time.
const CHUNK: f64 = 30.;

pub struct Finder {
    detectors: Vec<Detector>,
    readers: usize,
}

impl Finder {
    /// `engines`: one copy of the model is loaded for each. `cache`: where converted models are kept.
    pub fn new(
        model: &Path,
        cache: &Path,
        engines: &[Engine],
        threads: usize,
        readers: usize,
    ) -> anyhow::Result<Self> {
        let runtime: Environment = ort::init().with_telemetry(false).build()?;
        let detectors = engines
            .iter()
            .map(|&e| Detector::new(&runtime, model, e, threads, cache))
            .collect::<anyhow::Result<_>>()?;
        Ok(Self { detectors, readers })
    }

    /// Everyone in the frames between two times. If stopped, what is returned ends at the first part not finished.
    pub fn first_pass(
        &mut self,
        clip: &Path,
        from: f64,
        to: f64,
        detail: Detail,
        control: &Control,
    ) -> anyhow::Result<Vec<Frame>> {
        let chunks = (((to - from) / CHUNK).ceil() as usize).max(1);
        let edge = |i: usize| {
            if i == chunks {
                to
            } else {
                from + CHUNK * i as f64
            }
        };
        let (next, found) = (AtomicUsize::new(0), Mutex::new(vec![]));
        // How many frames each chunk has, known once it was read to its end.
        let expected = Mutex::new(vec![None; chunks]);
        let (inputs, queue) = flume::bounded::<(usize, Input)>(self.detectors.len() * 2);
        std::thread::scope(|scope| {
            let reading: Vec<_> = (0..self.readers.min(chunks))
                .map(|_| {
                    let inputs = inputs.clone();
                    let (next, expected) = (&next, &expected);
                    scope.spawn(move || -> anyhow::Result<()> {
                        let mut source = Source::open(clip, false, detail == Detail::Fast)?;
                        let every = (source.info.fps / 20.).round().max(1.) as i64;
                        loop {
                            let chunk = next.fetch_add(1, Relaxed);
                            if chunk >= chunks {
                                return Ok(());
                            }
                            let (begin, end) = (edge(chunk), edge(chunk + 1));
                            source.seek(begin)?;
                            let (mut count, mut last) = (0, f64::NEG_INFINITY);
                            while let Some((frame, time)) = source.next(begin)? {
                                if control.stopped() {
                                    return Ok(());
                                }
                                if time >= end && !(chunk + 1 == chunks && time <= end) {
                                    break;
                                }
                                let wanted = match detail {
                                    Detail::Fast => time - last >= 0.45,
                                    Detail::Precise => {
                                        (time * source.info.fps).round() as i64 % every == 0
                                    }
                                };
                                if !wanted {
                                    continue;
                                }
                                last = time;
                                count += 1;
                                let Info {
                                    turns,
                                    width,
                                    height,
                                    ..
                                } = source.info;
                                if inputs
                                    .send((chunk, Input::new(&frame, time, turns, width, height)?))
                                    .is_err()
                                {
                                    return Ok(());
                                }
                            }
                            expected.lock()[chunk] = Some(count);
                        }
                    })
                })
                .collect();
            drop(inputs);
            let detecting: Vec<_> = self
                .detectors
                .iter_mut()
                .map(|detector| {
                    let queue = queue.clone();
                    let found = &found;
                    scope.spawn(move || -> anyhow::Result<()> {
                        for (chunk, input) in queue.iter() {
                            if control.stopped() {
                                break;
                            }
                            let frame = detector.detect(&input)?;
                            let mut found = found.lock();
                            // Frames arrive nearly in order, so the latest one shows how far the work is.
                            (control.progress)(
                                ((frame.time - from) / (to - from).max(1e-3)).clamp(0., 0.99),
                            );
                            found.push((chunk, frame));
                        }
                        Ok(())
                    })
                })
                .collect();
            // Without this the readers would wait for ever if every detector stopped with an error.
            drop(queue);
            let outcomes: Vec<_> = detecting
                .into_iter()
                .chain(reading)
                .map(|t| t.join().expect("workers do not panic"))
                .collect();
            outcomes.into_iter().collect::<anyhow::Result<()>>()
        })?;
        let (found, expected) = (found.into_inner(), expected.into_inner());
        let finished = (0..chunks)
            .take_while(|&c| expected[c] == Some(found.iter().filter(|f| f.0 == c).count()))
            .count();
        anyhow::ensure!(
            finished == chunks || control.stopped(),
            "some frames were not analysed"
        );
        let mut frames: Vec<Frame> = found
            .into_iter()
            .filter(|f| f.0 < finished)
            .map(|f| f.1)
            .collect();
        frames.sort_by(|a, b| a.time.total_cmp(&b.time));
        Ok(frames)
    }

    /// Everyone in the frame shown at `time`.
    pub fn people_at(&mut self, clip: &Path, time: f64) -> anyhow::Result<Vec<Person>> {
        let mut source = Source::open(clip, false, false)?;
        source.seek(time)?;
        let Some((frame, at)) = source.next(time - 0.5 / source.info.fps)? else {
            return Ok(vec![]);
        };
        let Info {
            turns,
            width,
            height,
            ..
        } = source.info;
        Ok(self.detectors[0]
            .detect(&Input::new(&frame, at, turns, width, height)?)?
            .people)
    }

    /// Follows the pinned person through frames that were analysed before, with a second look where they were missed.
    pub fn follow(
        &mut self,
        clip: &Path,
        info: &Info,
        mut frames: Vec<Frame>,
        pins: &[Pin],
        settings: &Settings,
        control: &Control,
    ) -> Followed {
        let aspect = info.width as f64 / info.height as f64;
        let mut problem = None;
        // Each round shortens the gaps, which makes the next round's guess of where to look better.
        for _ in 0..3 {
            let samples = identity::solve(&frames, pins, aspect, settings);
            match self.look_again(clip, &mut frames, &samples, aspect, control) {
                Ok(gained) if gained > 0 && !control.stopped() => {}
                Ok(_) => break,
                Err(error) => {
                    problem = Some(error.to_string());
                    break;
                }
            }
        }
        Followed {
            samples: identity::solve(&frames, pins, aspect, settings),
            frames,
            problem,
        }
    }

    /// The first pass sees the whole picture shrunk to the model's size, so a climber high on the wall is small and
    /// is sometimes missed. For each such keyframe this looks at full size around the place where the climber should
    /// be, between the sightings before and after. What it finds is added to the frame's people, marked as a second
    /// look: it can fill gaps in the followed person's track, but it never changes who is who.
    ///
    /// Returns the number of frames that gained people.
    fn look_again(
        &mut self,
        clip: &Path,
        frames: &mut [Frame],
        samples: &[Sample],
        aspect: f64,
        control: &Control,
    ) -> anyhow::Result<usize> {
        let jobs = missed(samples);
        if jobs.is_empty() {
            return Ok(0);
        }
        let (next, existing) = (AtomicUsize::new(0), &*frames);
        let found = std::thread::scope(|scope| {
            let workers: Vec<_> = self
                .detectors
                .iter_mut()
                .take(jobs.len())
                .map(|detector| {
                    let (jobs, next) = (&jobs, &next);
                    scope.spawn(move || -> anyhow::Result<Vec<(usize, Vec<Person>)>> {
                        let mut source = Source::open(clip, false, true)?;
                        let mut found = vec![];
                        while let Some(job) = jobs.get(next.fetch_add(1, Relaxed)) {
                            if control.stopped() {
                                break;
                            }
                            let time = existing[job.frame].time;
                            source.seek(time)?;
                            let Some((frame, at)) = source.next(time - 0.002)? else {
                                continue;
                            };
                            // Only keyframes can be decoded on their own. Between them, Precise analysis has seen enough.
                            if (at - time).abs() > 0.002 {
                                continue;
                            }
                            let Info {
                                turns,
                                width,
                                height,
                                ..
                            } = source.info;
                            let picture = convert(
                                &frame,
                                turns,
                                Region {
                                    x: 0,
                                    y: 0,
                                    w: width,
                                    h: height,
                                },
                                1,
                            )?;
                            let people =
                                job.look(&picture, &existing[job.frame].people, detector, aspect)?;
                            if !people.is_empty() {
                                found.push((job.frame, people))
                            }
                        }
                        Ok(found)
                    })
                })
                .collect();
            let outcomes: Vec<_> = workers
                .into_iter()
                .map(|t| t.join().expect("workers do not panic"))
                .collect();
            outcomes.into_iter().collect::<anyhow::Result<Vec<_>>>()
        })?;
        let found: Vec<_> = found.into_iter().flatten().collect();
        let gained = found.len();
        for (frame, people) in found {
            frames[frame].people.extend(people)
        }
        Ok(gained)
    }
}

/// The person at a point (fractions of the picture, y going up): the smallest box around it, or else the nearest one.
pub fn person_at(people: &[Person], x: f64, y: f64) -> Option<[[f64; 2]; 2]> {
    let boxes = || people.iter().map(|p| p.rect);
    let away = |r: &[[f64; 2]; 2]| (r[0][0] + r[1][0] / 2. - x).hypot(r[0][1] + r[1][1] / 2. - y);
    boxes()
        .filter(|[[l, b], [w, h]]| x >= *l && x <= l + w && y >= *b && y <= b + h)
        .min_by(|a, b| (a[1][0] * a[1][1]).total_cmp(&(b[1][0] * b[1][1])))
        .or_else(|| {
            boxes()
                .filter(|r| away(r) < 0.08)
                .min_by(|a, b| away(a).total_cmp(&away(b)))
        })
}

/// A frame where the followed person was missed, with the box where they should be.
struct Job {
    frame: usize,
    expected: [[f64; 2]; 2],
    gap: f64,
}

fn missed(samples: &[Sample]) -> Vec<Job> {
    let known: Vec<_> = samples
        .iter()
        .enumerate()
        .filter_map(|(i, s)| Some((i, s.time, s.rect?)))
        .collect();
    let mut jobs = vec![];
    for pair in known.windows(2) {
        let ((a, start, ra), (b, end, rb)) = (pair[0], pair[1]);
        let gap = end - start;
        if gap > 30. {
            continue;
        }
        for frame in a + 1..b {
            let f = (samples[frame].time - start) / gap;
            let mix = |p: f64, q: f64| p + (q - p) * f;
            let centre = |i: usize| mix(ra[0][i] + ra[1][i] / 2., rb[0][i] + rb[1][i] / 2.);
            let (w, h) = (mix(ra[1][0], rb[1][0]), ra[1][1].max(rb[1][1]));
            jobs.push(Job {
                frame,
                expected: [[centre(0) - w / 2., centre(1) - h / 2.], [w, h]],
                gap,
            });
        }
    }
    jobs
}

impl Job {
    /// People who lean far into an overhang are often not recognised upright but clearly seen when the picture is
    /// tilted, so the looks differ in zoom, tilt and mirroring. They stop as soon as somebody is found where the
    /// climber should be.
    fn look(
        &self,
        picture: &Bgra,
        existing: &[Person],
        detector: &mut Detector,
        aspect: f64,
    ) -> anyhow::Result<Vec<Person>> {
        let [[x, y], [w, h]] = self.expected;
        let wide = 3.5 + 0.02 * self.gap.min(10.) / h.max(0.01);
        let mut found: Vec<Person> = vec![];
        for (zoom, tilt, mirrored) in [
            (wide, 0f64, false),
            (3.5, -30., false),
            (3.5, 30., false),
            (2.2, 0., false),
            (2., -30., false),
            (2.6, -60., false),
            (2., 30., false),
            (2.6, 60., false),
            (2.6, 0., true),
        ] {
            let mut people =
                View::new(picture, self.expected, zoom, tilt, mirrored).people(detector)?;
            // Leave out who is already known from the first pass or an earlier look. A faint first-pass box does not
            // count: the tracker ignores those.
            people.retain(|p| {
                p.score >= MIN_SCORE
                    && !existing
                        .iter()
                        .chain(&found)
                        .any(|k| k.score >= MIN_SCORE && overlap(&k.rect, &p.rect) > 0.45)
            });
            let near = people.iter().any(|p| {
                let [[px, py], [pw, ph]] = p.rect;
                let away =
                    ((px + pw / 2. - x - w / 2.) * aspect).hypot(py + ph / 2. - y - h / 2.) / h;
                let size = ph.max(pw * aspect) / h.max(w * aspect);
                away < 0.6 && size > 0.55 && size < 1.7
            });
            found.extend(people);
            if near {
                break;
            }
        }
        Ok(found)
    }
}

/// A square part of the picture around the expected place, possibly tilted or mirrored.
struct View<'a> {
    picture: &'a Bgra,
    side: f64,
    /// Picture pixels from the bottom left.
    centre: (f64, f64),
    /// Degrees, counterclockwise.
    tilt: f64,
    mirrored: bool,
}

impl<'a> View<'a> {
    fn new(
        picture: &'a Bgra,
        expected: [[f64; 2]; 2],
        zoom: f64,
        tilt: f64,
        mirrored: bool,
    ) -> Self {
        let (w, h) = (picture.width as f64, picture.height as f64);
        let [[ex, ey], [ew, eh]] = expected;
        let side = ((eh * h).max(ew * w) * zoom).min(h);
        let mut centre = ((ex + ew / 2.) * w, (ey + eh / 2.) * h);
        if tilt == 0. {
            // keep an upright view inside the picture
            centre.0 = if side >= w {
                w / 2.
            } else {
                centre.0.clamp(side / 2., w - side / 2.)
            };
            centre.1 = centre.1.clamp(side / 2., h - side / 2.);
        }
        Self {
            picture,
            side,
            centre,
            tilt,
            mirrored,
        }
    }

    /// From pixels of the view to pixels of the picture, both from the bottom left.
    fn back(&self, x: f64, y: f64) -> (f64, f64) {
        let (x, y) = (x - self.side / 2., y - self.side / 2.);
        let (sin, cos) = self.tilt.to_radians().sin_cos();
        let (x, y) = (x * cos + y * sin, y * cos - x * sin);
        (
            self.centre.0 + if self.mirrored { -x } else { x },
            self.centre.1 + y,
        )
    }

    fn colours(&self, x: f64, y: f64) -> Option<[f32; 3]> {
        let (x, y) = self.back(x, y);
        let (w, h) = (self.picture.width, self.picture.height);
        let y = h as f64 - y;
        if x < 0. || y < 0. || x >= w as f64 || y >= h as f64 {
            return None;
        }
        let (x, y) = ((x - 0.5).max(0.) as f32, (y - 0.5).max(0.) as f32);
        let (x0, y0) = (x as usize, y as usize);
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        let pixel =
            |x: usize, y: usize| &self.picture.data[(y.min(h - 1) * w + x.min(w - 1)) * 4..][..3];
        let (a, b, c, d) = (
            pixel(x0, y0),
            pixel(x0 + 1, y0),
            pixel(x0, y0 + 1),
            pixel(x0 + 1, y0 + 1),
        );
        Some(std::array::from_fn(|k| {
            (a[k] as f32 * (1. - fx) + b[k] as f32 * fx) * (1. - fy)
                + (c[k] as f32 * (1. - fx) + d[k] as f32 * fx) * fy
        }))
    }

    fn people(&self, detector: &mut Detector) -> anyhow::Result<Vec<Person>> {
        let input = Input::square(0., self.side, |x, y| self.colours(x, y));
        Ok(detector
            .detect(&input)?
            .people
            .into_iter()
            .filter_map(|p| self.in_picture(p))
            .collect())
    }

    /// A person found in the view, in fractions of the whole picture. Nothing for people cut off by the view's edge,
    /// which give partial boxes, unless it is also the edge of the picture.
    fn in_picture(&self, mut p: Person) -> Option<Person> {
        const EDGE: f64 = 0.01;
        let (w, h) = (self.picture.width as f64, self.picture.height as f64);
        let back = |x: f64, y: f64| {
            let q = self.back(x * self.side, y * self.side);
            [q.0 / w, q.1 / h]
        };
        let [[x, y], [bw, bh]] = p.rect;
        for (cut, ex, ey) in [
            (x < EDGE, 0., 0.5),
            (x + bw > 1. - EDGE, 1., 0.5),
            (y < EDGE, 0.5, 0.),
            (y + bh > 1. - EDGE, 0.5, 1.),
        ] {
            let inside = || back(ex, ey).iter().all(|v| *v > EDGE && *v < 1. - EDGE);
            if cut && inside() {
                return None;
            }
        }
        for k in &mut p.keypoints {
            let q = back(k[0] as f64, k[1] as f64);
            (k[0], k[1]) = (q[0] as f32, q[1] as f32);
        }
        if self.mirrored {
            // left and right change places
            for i in (1..16).step_by(2) {
                p.keypoints.swap(i, i + 1)
            }
        }
        p.rect = bounds(&[
            back(x, y),
            back(x + bw, y),
            back(x, y + bh),
            back(x + bw, y + bh),
        ]);
        // The upright box around a tilted box is too big; the joints show how far the body really reaches.
        let joints: Vec<_> = p
            .keypoints
            .iter()
            .filter(|k| k[2] > 0.4)
            .map(|k| [k[0] as f64, k[1] as f64])
            .collect();
        if self.tilt != 0. && joints.len() >= 6 {
            let margin = 0.08 * bw.max(bh) * self.side;
            let (outer, body) = (p.rect, bounds(&joints));
            let low = |i: usize, m: f64| (body[0][i] - m).max(outer[0][i]);
            let high =
                |i: usize, m: f64| (body[0][i] + body[1][i] + m).min(outer[0][i] + outer[1][i]);
            let (x, y, r, t) = (
                low(0, margin / w),
                low(1, margin / h),
                high(0, margin / w),
                high(1, margin / h),
            );
            p.rect = [[x, y], [r - x, t - y]];
        }
        p.second_look = Some(true);
        Some(p)
    }
}

fn bounds(points: &[[f64; 2]]) -> [[f64; 2]; 2] {
    let edge = |i: usize, pick: fn(f64, f64) -> f64, start: f64| {
        points.iter().map(|p| p[i]).fold(start, pick)
    };
    let low = [edge(0, f64::min, f64::MAX), edge(1, f64::min, f64::MAX)];
    [
        low,
        [
            edge(0, f64::max, f64::MIN) - low[0],
            edge(1, f64::max, f64::MIN) - low[1],
        ],
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 400x600, dark, with one bright pixel block at (300, 150) from the bottom left.
    fn picture() -> Bgra {
        let mut data = vec![10u8; 400 * 600 * 4];
        for y in 445..455 {
            for x in 295..305 {
                data[(y * 400 + x) * 4..][..3].fill(250)
            }
        }
        Bgra {
            width: 400,
            height: 600,
            data,
        }
    }

    #[test]
    fn every_view_shows_the_place_it_says_it_shows() {
        let picture = picture();
        for (tilt, mirrored) in [
            (0., false),
            (0., true),
            (30., false),
            (-60., false),
            (45., true),
        ] {
            let view = View::new(&picture, [[0.65, 0.2], [0.1, 0.1]], 3., tilt, mirrored);
            // The brightest place of the view, traced back to the picture.
            let mut best = (0., (0., 0.));
            for i in 0..90 * 90 {
                let at = (
                    (i % 90) as f64 * view.side / 90.,
                    (i / 90) as f64 * view.side / 90.,
                );
                if let Some(c) = view.colours(at.0, at.1)
                    && c[0] > best.0
                {
                    best = (c[0], view.back(at.0, at.1))
                }
            }
            let (x, y) = best.1;
            assert!(
                best.0 > 200. && (x - 300.).abs() < 7. && (y - 150.).abs() < 7.,
                "tilt {tilt} mirrored {mirrored}: {best:?}"
            );
        }
    }

    #[test]
    fn people_cut_off_by_the_view_are_left_out_except_at_the_edge_of_the_picture() {
        let picture = picture();
        let person = |rect| Person {
            rect,
            score: 0.9,
            keypoints: vec![[0.5, 0.5, 0.]; 17],
            signature: vec![],
            second_look: None,
        };
        let middle = View::new(&picture, [[0.45, 0.45], [0.1, 0.1]], 2., 0., false);
        assert!(middle.in_picture(person([[0., 0.4], [0.2, 0.2]])).is_none());
        let found = middle
            .in_picture(person([[0.25, 0.25], [0.5, 0.5]]))
            .unwrap();
        // The view is 120 pixels wide around the middle, so half of it is 60 of 400 and 60 of 600 pixels.
        assert!(
            (found.rect[0][0] - 0.425).abs() < 1e-9
                && (found.rect[1][0] - 0.15).abs() < 1e-9
                && (found.rect[1][1] - 0.1).abs() < 1e-9
        );
        assert_eq!(found.second_look, Some(true));
        let corner = View::new(&picture, [[0., 0.45], [0.1, 0.1]], 2., 0., false);
        assert!(corner.in_picture(person([[0., 0.4], [0.2, 0.2]])).is_some());
    }

    #[test]
    fn missed_frames_get_the_place_between_the_sightings() {
        let seen = |time: f64, y: f64| Sample {
            time,
            rect: Some([[0.4, y], [0.1, 0.2]]),
            anchor: None,
            keypoints: None,
        };
        let gap = |time: f64| Sample {
            time,
            rect: None,
            anchor: None,
            keypoints: None,
        };
        let jobs = missed(&[
            gap(0.),
            seen(1., 0.2),
            gap(2.),
            gap(3.),
            seen(4., 0.5),
            seen(40., 0.5),
            gap(60.),
            seen(80., 0.5),
        ]);
        assert_eq!(jobs.iter().map(|j| j.frame).collect::<Vec<_>>(), [2, 3]);
        assert!((jobs[0].expected[0][1] - 0.3).abs() < 1e-9);
    }
}
