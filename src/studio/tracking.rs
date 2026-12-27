//! Selecting, following and correcting a person, and finding climbs: the work that runs in the background.

use super::{Mode, Studio, clock, plural};
use climber_tracker::{
    analysis::{Control, Detail, Finder, Followed, person_at},
    coverage::{Coverage, Kind},
    detect::Frame,
    identity::{self, Climb, Pin},
};
use gpui::{Context, TaskExt as _};
use std::sync::{
    Arc,
    atomic::{AtomicU32, Ordering::Relaxed},
};

/// Work on the clip that takes a while.
pub struct Work {
    pub control: Control,
    pub label: &'static str,
    progress: Arc<AtomicU32>,
}
impl Work {
    pub fn progress(&self) -> f32 {
        f32::from_bits(self.progress.load(Relaxed))
    }
}

fn summary(coverage: &[Coverage]) -> String {
    if coverage.iter().all(|c| c.kind == Kind::Absent) {
        return "The climber was not found. Go to a frame where they are clearly visible, select them and track again.".into();
    }
    let lost = coverage.iter().filter(|c| c.kind == Kind::Lost).count();
    let how = if lost == 0 {
        " without losing them.".into()
    } else {
        format!(
            "; lost them in {}, shown in red under the video.",
            plural(lost, "place")
        )
    };
    format!(
        "Followed the climber{how} If it follows the wrong person somewhere, go there in Source view, click the right one and correct it."
    )
}

/// The second look only fills gaps, so the track is kept when it fails, but the user should know.
pub(super) fn note(problem: &Option<String>) -> String {
    problem.as_ref().map_or(String::new(), |p| {
        format!(
            " The closer look at missed places failed, so there may be more gaps than usual: {p}"
        )
    })
}

/// A clear sighting in the middle of a climb identifies the person best.
pub(super) fn pin_for(climb: &Climb) -> Option<Pin> {
    let seen: Vec<_> = climb
        .samples
        .iter()
        .filter(|s| s.time >= climb.start && s.time <= climb.end)
        .filter_map(|s| Some((s.time, s.rect?)))
        .collect();
    seen.get(seen.len() / 2)
        .map(|&(time, rect)| Pin { time, rect })
}

impl Studio {
    /// Runs `job` on its own thread with the pose model, then `done` back here.
    pub(super) fn start<T: Send + 'static>(
        &mut self,
        label: &'static str,
        cx: &mut Context<Self>,
        job: impl FnOnce(&mut Finder, &Control) -> anyhow::Result<T> + Send + 'static,
        done: impl FnOnce(&mut Self, anyhow::Result<T>, &mut Context<Self>) + 'static,
    ) {
        if self.is_busy() {
            return;
        }
        self.pause();
        self.status = format!("{label}…");
        let progress = Arc::new(AtomicU32::new(0));
        let ours = progress.clone();
        let control = Control {
            progress: Arc::new(move |p| ours.store((p as f32).to_bits(), Relaxed)),
            ..Control::default()
        };
        self.work = Some(Work {
            control: control.clone(),
            label,
            progress,
        });
        let model = self.model.clone();
        let (send, result) = flume::bounded(1);
        std::thread::spawn(move || {
            // Nobody is waiting any more if the window was closed.
            send.send(model.with(|finder| job(finder, &control))).ok();
        });
        cx.spawn(async move |studio, cx| {
            let result = result
                .recv_async()
                .await
                .unwrap_or_else(|_| Err(anyhow::anyhow!("it ended unexpectedly")));
            studio.update(cx, |studio, cx| {
                studio.work = None;
                done(studio, result, cx);
                cx.notify()
            })
        })
        .detach_and_log_err(cx);
    }

    pub fn stop(&mut self) {
        if let Some(work) = &self.work {
            work.control.stop.store(true, Relaxed)
        }
    }

    pub(super) fn rules(&self) -> identity::Settings {
        identity::Settings {
            follow_next: self.project.follow_next_climber,
            ..Default::default()
        }
    }

    pub(super) fn follow(&mut self, followed: Followed, pins: Vec<Pin>) {
        (
            self.project.frames,
            self.project.samples,
            self.project.pins,
            self.selection,
        ) = (followed.frames, followed.samples, pins, None);
        self.track_changed();
    }

    /// Selects the person at a point of the picture.
    pub fn pick(&mut self, x: f64, y: f64, cx: &mut Context<Self>) {
        let Some(clip) = &self.clip else { return };
        let (path, time) = (clip.path.clone(), clip.player.time());
        self.start("Looking for the person", cx, move |finder, _| finder.people_at(&path, time), move |studio, people, _| match people {
            Err(error) => studio.status = format!("Could not look for people: {error}"),
            Ok(people) => match person_at(&people, x, y) {
                None => studio.status = "No person found there. Drag a box around the climber instead.".into(),
                Some(found) => {
                    studio.selection = Some(found);
                    studio.status = if studio.can_correct() { "Person selected. Press Follow this person from here to correct the track." }
                        else { "Climber selected. Press Track from here to follow them to the end." }.into();
                }
            },
        });
    }

    /// The playhead is in a part that was analysed, so a selection there can correct the track at once.
    pub fn can_correct(&self) -> bool {
        let (Some(a), Some(b)) = (self.project.frames.first(), self.project.frames.last()) else {
            return false;
        };
        self.time() >= a.time - 1. && self.time() <= b.time + 1.
    }

    /// Analyses from the playhead to the end of the range and follows the selected person.
    pub fn track(&mut self, cx: &mut Context<Self>) {
        let (Some(clip), Some(rect), (_, end), now) =
            (&self.clip, self.selection, self.range(), self.time())
        else {
            return;
        };
        if now >= end - 0.1 {
            self.status =
                "The playhead is past the out point. Move it inside the range first.".into();
            return;
        }
        let (path, info, detail, rules) = (
            clip.path.clone(),
            clip.player.info.clone(),
            self.detail,
            self.rules(),
        );
        let (old, mut pins) = (self.project.frames.clone(), self.project.pins.clone());
        // Keyframes are about a second apart: begin with the one before the playhead.
        let from = (now - 1.1).max(0.);
        self.start(
            "Tracking",
            cx,
            move |finder, control| {
                let new = finder.first_pass(&path, from, end, detail, control)?;
                let (Some(first), Some(last)) =
                    (new.first().map(|f| f.time), new.last().map(|f| f.time))
                else {
                    return Ok(None);
                };
                let stopped = control.stop.load(Relaxed);
                let count = new.len();
                // What was analysed outside this span stays.
                let outside = |t: f64| t < first - 0.002 || t > last + 0.002;
                let mut frames: Vec<Frame> = old
                    .into_iter()
                    .filter(|f| outside(f.time))
                    .chain(new)
                    .collect();
                frames.sort_by(|a, b| a.time.total_cmp(&b.time));
                pins.retain(|p| p.time < now - 0.002 || p.time > last);
                pins.push(Pin { time: now, rect });
                pins.sort_by(|a, b| a.time.total_cmp(&b.time));
                let followed = finder.follow(&path, &info, frames, &pins, &rules, control);
                Ok(Some((followed, pins, stopped.then_some(count))))
            },
            |studio, result, _| match result {
                Err(error) => studio.status = format!("Tracking failed: {error}"),
                Ok(None) => studio.status = "Stopped before anything was tracked.".into(),
                Ok(Some((followed, pins, stopped))) => {
                    let note = note(&followed.problem);
                    studio.follow(followed, pins);
                    studio.status = format!(
                        "{}{}{note}",
                        stopped.map_or(String::new(), |n| format!(
                            "Stopped. Kept {}. ",
                            plural(n, "analysed frame")
                        )),
                        summary(&studio.coverage)
                    );
                    if stopped.is_none() {
                        studio.set_mode(Mode::Cropped)
                    }
                }
            },
        );
    }

    /// Follows other pins through what was analysed before, looking again only where the person was missed.
    pub(super) fn refollow(
        &mut self,
        pins: Vec<Pin>,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self) -> String + 'static,
    ) {
        let Some(clip) = &self.clip else { return };
        let (path, info, frames, rules) = (
            clip.path.clone(),
            clip.player.info.clone(),
            self.project.frames.clone(),
            self.rules(),
        );
        self.start(
            "Following",
            cx,
            move |finder, control| {
                let followed = finder.follow(&path, &info, frames, &pins, &rules, control);
                Ok((followed, pins))
            },
            |studio, result, _| match result {
                Err(error) => studio.status = format!("Could not correct the track: {error}"),
                Ok((followed, pins)) => {
                    let note = note(&followed.problem);
                    studio.follow(followed, pins);
                    studio.status = done(studio) + &note;
                }
            },
        );
    }

    pub fn correct(&mut self, cx: &mut Context<Self>) {
        let (Some(rect), true, now) = (self.selection, self.can_correct(), self.time()) else {
            return;
        };
        // A second correction at the same place replaces the first.
        let mut pins: Vec<Pin> = self
            .project
            .pins
            .iter()
            .filter(|p| (p.time - now).abs() > 1.)
            .cloned()
            .collect();
        pins.push(Pin { time: now, rect });
        pins.sort_by(|a, b| a.time.total_cmp(&b.time));
        self.refollow(pins, cx, |studio| {
            format!("Corrected. {}", summary(&studio.coverage))
        });
    }

    pub fn remove_pin(&mut self, time: f64, cx: &mut Context<Self>) {
        let pins = self
            .project
            .pins
            .iter()
            .filter(|p| p.time != time)
            .cloned()
            .collect();
        self.refollow(pins, cx, |_| "Correction removed.".into());
    }

    pub fn clear_track(&mut self) {
        let p = &mut self.project;
        (p.frames, p.pins, p.climbs, p.samples) = Default::default();
        self.track_changed();
        self.status = "Track cleared.".into();
    }

    /// Goes to the next place where the climber was lost, starting over after the last one.
    pub fn next_problem(&mut self) {
        let lost = || self.coverage.iter().filter(|c| c.kind == Kind::Lost);
        let Some(next) = lost()
            .find(|c| c.start > self.time() + 0.1)
            .or(lost().next())
            .copied()
        else {
            return;
        };
        self.set_mode(Mode::Source);
        self.seek(next.start + 0.05, true);
        self.status = format!(
            "Lost from {} to {}. Click the climber in this part, or drag a box around them, then correct it.",
            clock(next.start),
            clock(next.end)
        );
    }

    /// Lists every climb in the range, by anyone. Analyses the parts of the range that were not analysed yet.
    pub fn find_climbs(&mut self, cx: &mut Context<Self>) {
        let Some(clip) = &self.clip else { return };
        let (path, info, rules, (start, end)) = (
            clip.path.clone(),
            clip.player.info.clone(),
            self.rules(),
            self.range(),
        );
        let (mut frames, pins) = (self.project.frames.clone(), self.project.pins.clone());
        let missing: Vec<(f64, f64)> = match (frames.first(), frames.last()) {
            (Some(a), Some(b)) => [(start, a.time.min(end)), (b.time.max(start), end)]
                .into_iter()
                .filter(|(a, b)| b - a > 2.)
                .collect(),
            _ => vec![(start, end)],
        };
        self.start(
            "Looking for climbs",
            cx,
            move |finder, control| {
                for &(from, to) in &missing {
                    let new = finder.first_pass(&path, from, to, Detail::Fast, control)?;
                    if control.stop.load(Relaxed) {
                        return Ok(None);
                    }
                    let known: Vec<f64> = frames.iter().map(|f| f.time).collect();
                    frames.extend(
                        new.into_iter()
                            .filter(|f| known.iter().all(|k| (k - f.time).abs() > 0.002)),
                    );
                    frames.sort_by(|a, b| a.time.total_cmp(&b.time));
                }
                let aspect = info.width as f64 / info.height as f64;
                let samples = (!missing.is_empty() && !pins.is_empty())
                    .then(|| identity::solve(&frames, &pins, aspect, &rules));
                let climbs: Vec<Climb> = identity::climbs(&frames, aspect, &Default::default())
                    .into_iter()
                    .filter(|c| c.end > start && c.start < end)
                    .collect();
                Ok(Some((frames, samples, climbs)))
            },
            |studio, result, _| match result {
                Err(error) => studio.status = format!("Could not look for climbs: {error}"),
                Ok(None) => studio.status = "Stopped.".into(),
                Ok(Some((frames, samples, climbs))) => {
                    studio.status = if climbs.is_empty() {
                        "No climbs found in this range.".into()
                    } else {
                        format!("Found {}.", plural(climbs.len(), "climb"))
                    };
                    (studio.project.frames, studio.project.climbs) = (frames, climbs);
                    if let Some(samples) = samples {
                        studio.project.samples = samples;
                        studio.track_changed()
                    }
                    studio.touch();
                }
            },
        );
    }

    pub(super) fn span(&self, climb: &Climb) -> (f64, f64) {
        (
            (climb.start - 2.).max(0.),
            (climb.end + 2.).min(self.duration()),
        )
    }

    /// Trims to one climb and follows that climber.
    pub fn show(&mut self, climb: &Climb, cx: &mut Context<Self>) {
        let (Some(pin), (start, end), began) = (pin_for(climb), self.span(climb), climb.start)
        else {
            return;
        };
        self.refollow(vec![pin], cx, move |studio| {
            (studio.project.in_point, studio.project.out_point) = (Some(start), Some(end));
            studio.set_mode(Mode::Cropped);
            studio.seek(start, true);
            format!(
                "Showing the climb at {}. {}",
                clock(began),
                summary(&studio.coverage)
            )
        });
    }
}
