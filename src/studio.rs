//! The open clip and everything that can be done with it. `view` draws it.

use crate::{
    player::{Player, View},
    queue::{Event, Queue},
};
mod autosave;
mod exporting;
mod pose_model;
mod slider;
mod tracking;

pub use slider::Slider;
pub use tracking::Work;

use autosave::Autosave;
use pose_model::PoseModel;

use climber_tracker::{
    analysis::Detail,
    coverage::{Coverage, coverage},
    framing::{CropPath, Rect},
    lut::Lut,
    project::{Loaded, Project, data_folder},
    render::Shot,
    skeleton::Skeleton,
    timing::{Rate, Slow},
};
use gpui::{
    Bounds, Context, Entity, FocusHandle, PathPromptOptions, Pixels, Point, TaskExt as _,
    prelude::*,
};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    time::Duration,
};

/// A box as fractions of the picture: the bottom left corner and the size.
pub type Box2 = [[f64; 2]; 2];

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mode {
    Source,
    Cropped,
}

/// What the mouse is dragging.
#[derive(Clone, Copy)]
pub enum Drag {
    Scrub,
    Slider(Slider),
    Box {
        from: Point<Pixels>,
        to: Point<Pixels>,
    },
}

pub struct Clip {
    pub path: PathBuf,
    pub player: Player,
    /// False while this clip has saved work that can be neither read nor put aside.
    may_save: bool,
}

/// The open clip with everything that can be done to it. `view` draws it.
pub struct Studio {
    pub clip: Option<Clip>,
    pub project: Project,
    pub mode: Mode,
    pub detail: Detail,
    pub selection: Option<Box2>,
    pub work: Option<Work>,
    pub status: String,
    pub coverage: Vec<Coverage>,
    pub path: Option<Arc<CropPath>>,
    pub skeleton_usable: bool,
    pub skeleton: Option<Skeleton>,
    pub lut: Option<Arc<Lut>>,
    /// Start of a slow part whose end is not set yet.
    pub slow_start: Option<f64>,
    /// Straight lines over the cropped preview, to judge the lens correction. Never exported.
    pub grid: bool,
    pub queue: Entity<Queue>,
    pub drag: Option<Drag>,
    pub focus: FocusHandle,
    /// Where things are on screen, for the mouse.
    pub picture_area: Rc<Cell<Bounds<Pixels>>>,
    pub timeline: Rc<Cell<Bounds<Pixels>>>,
    pub sliders: Rc<RefCell<HashMap<Slider, Bounds<Pixels>>>>,
    /// The space for the picture in pixels of the screen, width and height in one number, read while drawing.
    pub space: Arc<AtomicU64>,
    drawn_space: u64,
    data: PathBuf,
    model: PoseModel,
    autosave: Autosave,
    pub asking: bool,
    pub quitting: bool,
}

pub fn clock(t: f64) -> String {
    format!("{}:{:05.2}", t as u64 / 60, t % 60.)
}
fn plural(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}
fn name_of(file: &Path) -> String {
    file.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into()
}
const PAUSE_HINT: &str =
    "Pause on a frame where the climber is visible, then click them, or drag a box around them.";

impl Studio {
    /// `data`: the app's folder for saved work.
    pub fn new(data: PathBuf, cx: &mut Context<Self>) -> Self {
        let mut studio = Self {
            clip: None,
            project: Project::default(),
            mode: Mode::Source,
            detail: Detail::Fast,
            selection: None,
            work: None,
            status: "Open or drop a video to start.".into(),
            coverage: vec![],
            path: None,
            skeleton_usable: false,
            skeleton: None,
            lut: None,
            slow_start: None,
            grid: false,
            queue: cx.new(|_| Queue::default()),
            drag: None,
            focus: cx.focus_handle(),
            picture_area: Default::default(),
            timeline: Default::default(),
            sliders: Default::default(),
            space: Default::default(),
            drawn_space: 0,
            data,
            model: PoseModel::locate(),
            autosave: Autosave::default(),
            asking: false,
            quitting: false,
        };
        cx.observe(&studio.queue, |_, _, cx| cx.notify()).detach();
        cx.subscribe(&studio.queue, |studio, _, event, cx| {
            let Event::Finished { file, error } = event else {
                return;
            };
            let name = name_of(file);
            studio.status = match error {
                None => format!("Exported {name}."),
                Some(error) => format!("Could not export {name}: {error}"),
            };
            cx.notify()
        })
        .detach();
        if let Ok(last) = std::fs::read_to_string(studio.last_lut())
            && Path::new(&last).is_file()
        {
            studio.load_lut(Path::new(&last))
        }
        if studio.model.is_missing() {
            studio.status = "The pose model yolo26s-pose.onnx is missing, so climbers cannot be found. Install the app again.".into()
        }
        cx.on_app_quit(|studio, cx| {
            studio.save_now();
            studio.finish_saving();
            studio.queue.read(cx).abandon();
            async {}
        })
        .detach();
        // Progress bars, and saving a second after the last change.
        cx.spawn(async move |studio, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
                let alive = studio.update(cx, |studio, cx| {
                    if studio.autosave.is_due() {
                        studio.save_now();
                        cx.notify()
                    }
                    if studio.autosave.is_written() {
                        studio.finish_saving();
                        cx.notify()
                    }
                    if studio.work.is_some() || studio.queue.read(cx).is_running() {
                        cx.notify()
                    }
                });
                if alive.is_err() {
                    return;
                }
            }
        })
        .detach();
        studio
    }

    /// A clip is open and nothing is being worked out, so settings can be changed.
    pub fn is_ready(&self) -> bool {
        self.clip.is_some() && !self.is_busy()
    }
    pub fn is_busy(&self) -> bool {
        self.work.is_some()
    }
    pub fn time(&self) -> f64 {
        self.clip.as_ref().map_or(0., |c| c.player.time())
    }
    pub fn duration(&self) -> f64 {
        self.clip.as_ref().map_or(0., |c| c.player.info.duration)
    }
    pub fn range(&self) -> (f64, f64) {
        (
            self.project.in_point.unwrap_or(0.),
            self.project.out_point.unwrap_or(self.duration()),
        )
    }
    fn size(&self) -> (f64, f64) {
        self.clip.as_ref().map_or((1., 1.), |c| {
            (c.player.info.width as f64, c.player.info.height as f64)
        })
    }
    fn player(&mut self) -> Option<&mut Player> {
        self.clip.as_mut().map(|c| &mut c.player)
    }

    /// Asks for a file, or a folder, and goes on with it unless the user cancels.
    fn ask_for_path(
        &self,
        folder: bool,
        label: &'static str,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, PathBuf, &mut Context<Self>) + 'static,
    ) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: !folder,
            directories: folder,
            multiple: false,
            prompt: Some(label.into()),
        });
        cx.spawn(async move |studio, cx| {
            let chosen = chosen.await??.and_then(|paths| paths.into_iter().next());
            if let Some(path) = chosen {
                studio.update(cx, |studio, cx| {
                    then(studio, path, cx);
                    cx.notify()
                })?;
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    // Opening

    pub fn ask_for_video(&mut self, cx: &mut Context<Self>) {
        self.ask_for_path(false, "Open", cx, |studio, file, _| studio.open(&file));
    }

    pub fn open(&mut self, file: &Path) {
        if self.is_busy() {
            self.status =
                "Wait for the current work to finish, or stop it, before opening another video."
                    .into();
            return;
        }
        self.save_now();
        self.finish_saving();
        // Nothing worth seeing, until the saved work is read below.
        let corner = Rect {
            x: 0.,
            y: 0.,
            w: 2.,
            h: 2.,
        };
        let opened = Player::open(
            file,
            Arc::new(move |_| Shot {
                crop: corner,
                lens: None,
                grade: None,
                width: 2,
                height: 2,
            }),
        );
        let player = match opened {
            Ok(player) => player,
            Err(error) => {
                self.status = format!("Could not open {}: {error}", name_of(file));
                return;
            }
        };
        let (mut saved, mut problem, mut may_save) = (None, None, true);
        match Project::load(file, &self.projects()) {
            Ok(Loaded::Nothing) => {}
            Ok(Loaded::Work(project)) => saved = Some(*project),
            Ok(Loaded::Unreadable { kept, reason }) => {
                log::warn!("saved work: {reason}");
                may_save = kept.is_some();
                problem = Some(format!(
                    "Your earlier work on this clip could not be read. {}",
                    kept.map_or(
                        "It was left as it is, so new work on this clip will not be saved.".into(),
                        |k| format!("It was kept as {}.", name_of(&k))
                    )
                ));
            }
            Err(error) => {
                problem = Some(format!(
                    "Your earlier work on this clip could not be read: {error}"
                ))
            }
        }
        if let Some(old) = self.clip.replace(Clip {
            path: file.into(),
            player,
            may_save,
        }) {
            self.leftover(old)
        }
        let has_work = saved.as_ref().is_some_and(|p| !p.samples.is_empty());
        self.project = saved.unwrap_or_else(|| Project {
            // A new clip starts with the current look.
            framing: self.project.framing.clone(),
            quality: self.project.quality,
            codec: self.project.codec,
            lut_path: self.project.lut_path.clone(),
            lut_intensity: self.project.lut_intensity,
            ..Project::default()
        });
        self.lut = self
            .project
            .lut_path
            .as_ref()
            .and_then(|p| match &self.lut {
                Some(lut) if lut.file == Path::new(p) => Some(lut.clone()),
                _ => Lut::open(Path::new(p)).ok().map(Arc::new),
            });
        self.selection = None;
        self.slow_start = None;
        self.drag = None;
        self.mode = Mode::Source;
        self.track_changed();
        // Opening is not a change.
        self.autosave.take_change();
        let info = &self.clip.as_ref().expect("just opened").player.info;
        self.status = problem.unwrap_or_else(|| {
            if has_work {
                "Opened with your earlier work on this clip. Changes are saved as you go.".into()
            } else {
                format!(
                    "{}×{}, {:.2} frames a second, {}. {PAUSE_HINT}",
                    info.width,
                    info.height,
                    info.fps,
                    clock(info.duration)
                )
            }
        });
    }

    /// Pictures of a closed clip still have to be freed by the window.
    fn leftover(&mut self, mut old: Clip) {
        let stale = old.player.take_bitmaps();
        if let Some(player) = self.player() {
            player.stale.extend(stale)
        }
    }

    // Saving

    fn projects(&self) -> PathBuf {
        self.data.join("Projects")
    }

    fn touch(&mut self) {
        if self.clip.is_some() {
            self.autosave.changed()
        }
    }

    /// Saves in the background. `finish_saving` waits for it.
    pub fn save_now(&mut self) {
        if !self.autosave.take_change() {
            return;
        }
        self.finish_saving();
        if let Some(clip) = self.clip.as_ref().filter(|c| c.may_save) {
            let folder = self.projects();
            self.autosave.save(&self.project, &clip.path, folder);
        }
    }

    pub fn finish_saving(&mut self) {
        if let Err(error) = self.autosave.finish() {
            self.status = format!("Could not save your work: {error:#}")
        }
    }

    // What is on screen

    /// The followed person changed.
    fn track_changed(&mut self) {
        self.coverage = coverage(&self.project.samples);
        self.skeleton_usable = Skeleton::is_usable(&self.project.samples);
        self.framing_changed();
    }

    fn framing_changed(&mut self) {
        let Some(clip) = &self.clip else { return };
        let info = &clip.player.info;
        self.path = Some(Arc::new(CropPath::new(
            &self.project.samples,
            info.width as f64,
            info.height as f64,
            info.fps,
            info.duration,
            &self.project.framing,
        )));
        self.look_changed();
    }

    pub fn look_changed(&mut self) {
        self.touch();
        self.skeleton = (self.project.skeleton && self.skeleton_usable)
            .then(|| Skeleton::new(&self.project.samples));
        let view = self.view();
        if let (Some(view), Some(player)) = (view, self.player()) {
            player.set_view(view)
        }
    }

    /// How to draw a frame as it should look now.
    fn view(&mut self) -> Option<View> {
        let (info, path) = (&self.clip.as_ref()?.player.info, self.path.clone()?);
        let whole = Rect {
            x: 0.,
            y: 0.,
            w: info.width as f64,
            h: info.height as f64,
        };
        let (lut, amount, ratio, cropped, space) = (
            self.lut.clone(),
            self.project.lut_intensity as f32,
            self.project.framing.aspect.ratio(),
            self.mode == Mode::Cropped,
            self.space.clone(),
        );
        let (full, _) = CropPath::full_crop(whole.w, whole.h, ratio);
        self.drawn_space = self.space.load(Relaxed);
        Some(Arc::new(move |time| {
            let (sw, sh) = match space.load(Relaxed) {
                0 => (1200., 1200.),
                s => ((s >> 32) as f64, (s & 0xffff_ffff) as f64),
            };
            let (crop, lens) = if cropped {
                (path.at(time), path.lens)
            } else {
                (whole, None)
            };
            // No more pixels than the screen shows or the clip has.
            let (w, h) = if cropped {
                (full, full / ratio)
            } else {
                (whole.w, whole.h)
            };
            let k = (sw / w).min(sh / h).min(1.);
            Shot {
                crop,
                lens,
                grade: lut.clone().map(|lut| (lut, amount)),
                width: ((w * k) as usize).max(2),
                height: ((h * k) as usize).max(2),
            }
        }))
    }

    /// Draws the paused picture again when the window got larger or smaller.
    pub fn check_space(&mut self) {
        let side = |s: u64| (s >> 32) as f64 + (s & 0xffff_ffff) as f64;
        let (now, then) = (self.space.load(Relaxed), self.drawn_space);
        if now == then
            || self.drag.is_some()
            || (then != 0 && (side(now) / side(then) - 1.).abs() < 0.05)
        {
            return;
        }
        let view = self.view();
        if let (Some(view), Some(player)) = (view, self.player()) {
            player.set_view(view)
        }
    }

    pub fn set_mode(&mut self, mode: Mode) {
        if self.mode != mode {
            self.mode = mode;
            self.look_changed()
        }
    }

    /// Changes a setting of the framing.
    pub fn frame_with(&mut self, change: impl FnOnce(&mut climber_tracker::framing::Settings)) {
        change(&mut self.project.framing);
        self.framing_changed()
    }
    /// Changes a setting that does not alter the preview.
    pub fn set(&mut self, change: impl FnOnce(&mut Project)) {
        change(&mut self.project);
        self.touch()
    }

    pub fn slide(&mut self, slider: Slider, part: f64) {
        let (low, high) = slider.range();
        slider.set(&mut self.project, low + (high - low) * part.clamp(0., 1.));
        if slider == Slider::Intensity {
            self.look_changed()
        } else {
            self.framing_changed()
        }
    }

    /// The followed person's box now. Between two sightings up to 3 s apart it is on its way from one to the other.
    pub fn current_box(&self) -> Option<Box2> {
        let (samples, now) = (&self.project.samples, self.time());
        let frame = 1. / self.clip.as_ref()?.player.info.fps;
        let i = samples.partition_point(|s| s.time <= now + 0.5 * frame);
        let (a, from) = samples[..i]
            .iter()
            .rev()
            .find_map(|s| Some((s.time, s.rect?)))?;
        if now - a < 1.5 * frame {
            return Some(from);
        }
        let (b, to) = samples[i..].iter().find_map(|s| Some((s.time, s.rect?)))?;
        if b - a > 3. {
            return None;
        }
        let f = (now - a) / (b - a);
        Some(std::array::from_fn(|i| {
            std::array::from_fn(|j| from[i][j] + (to[i][j] - from[i][j]) * f)
        }))
    }

    // Transport

    pub fn toggle_play(&mut self) {
        let (slow, slowdown) = (self.project.slow.clone(), self.project.slowdown);
        if let Some(player) = self.player() {
            if player.is_playing() {
                player.pause()
            } else {
                player.play(&slow, slowdown)
            }
        }
    }
    pub fn pause(&mut self) {
        if let Some(player) = self.player() {
            player.pause()
        }
    }
    pub fn seek(&mut self, time: f64, exact: bool) {
        let Some(player) = self.player() else { return };
        player.pause();
        player.seek(time, exact);
    }
    pub fn step(&mut self, frames: i32) {
        if let Some(player) = self.player() {
            player.step(frames)
        }
    }

    pub fn scrub(&mut self, at: Point<Pixels>, exact: bool) {
        let bar = self.timeline.get();
        self.seek(
            ((at.x - bar.origin.x) / bar.size.width).clamp(0., 1.) as f64 * self.duration(),
            exact,
        );
    }

    // Range

    pub fn set_in(&mut self) {
        let now = self.time();
        self.project.in_point = Some(now);
        if self.project.out_point.is_some_and(|o| o <= now) {
            self.project.out_point = None
        }
        self.touch();
    }
    pub fn set_out(&mut self) {
        let now = self.time();
        self.project.out_point = Some(now);
        if self.project.in_point.is_some_and(|i| i >= now) {
            self.project.in_point = None
        }
        self.touch();
    }
    pub fn clear_range(&mut self) {
        (self.project.in_point, self.project.out_point) = (None, None);
        self.touch()
    }

    // Look

    fn last_lut(&self) -> PathBuf {
        self.data.join("last-lut.txt")
    }

    pub fn ask_for_lut(&mut self, cx: &mut Context<Self>) {
        self.ask_for_path(false, "Load LUT", cx, |studio, file, _| {
            studio.load_lut(&file)
        });
    }
    pub fn load_lut(&mut self, file: &Path) {
        match Lut::open(file) {
            Ok(lut) => {
                self.status = format!("Loaded LUT {} ({}³).", lut.name, lut.size);
                self.lut = Some(Arc::new(lut));
                self.project.lut_path = Some(file.to_string_lossy().into());
                let remembered = std::fs::create_dir_all(&self.data).and_then(|_| {
                    std::fs::write(self.last_lut(), file.to_string_lossy().as_bytes())
                });
                if let Err(error) = remembered {
                    log::warn!("the LUT will not be loaded at the next start: {error}")
                }
                self.look_changed();
            }
            Err(error) => self.status = format!("Could not load {}: {error}", name_of(file)),
        }
    }
    pub fn remove_lut(&mut self) {
        (self.lut, self.project.lut_path) = (None, None);
        if let Err(error) = std::fs::remove_file(self.last_lut())
            && error.kind() != std::io::ErrorKind::NotFound
        {
            log::warn!("the removed LUT will be back at the next start: {error}")
        }
        self.look_changed();
    }

    // Slow motion

    pub fn mark_slow(&mut self) {
        let now = self.time();
        let Some(other) = self.slow_start.take() else {
            self.slow_start = Some(now);
            return;
        };
        let (mut a, mut b) = (now.min(other), now.max(other));
        if b - a <= 0.1 {
            self.slow_start = Some(other);
            self.status = "Move the playhead to the end of the slow part first.".into();
            return;
        }
        // A 60 fps clip has enough frames for 2.5× at 24.
        if self.project.slow.is_empty() && self.project.rate == Rate::Source {
            self.project.rate = Rate::Fps24
        }
        // Overlapping parts become one.
        self.project.slow.retain(|s| {
            let apart = s.start > b || s.end < a;
            if !apart {
                (a, b) = (a.min(s.start), b.max(s.end))
            }
            apart
        });
        self.project.slow.push(Slow::new(a, b));
        self.project
            .slow
            .sort_by(|x, y| x.start.total_cmp(&y.start));
        self.touch();
    }
    pub fn remove_slow(&mut self, id: &str) {
        self.set(|p| p.slow.retain(|s| s.id != id))
    }
}

pub fn default_data() -> PathBuf {
    data_folder()
}
