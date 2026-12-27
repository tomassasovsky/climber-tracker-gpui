//! Uses the app like a person does, with clicks, drags and keys, on a short made-up clip.

use crate::{
    bind_keys, open_studio,
    studio::{Mode, Slider, Studio},
};
use climber_tracker::{framing::Aspect, project::Codec};
use gpui::{
    Context, Entity, IntoElement, Modifiers, MouseButton, Pixels, Point, Render, TestAppContext,
    VisualTestContext, point, px,
};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const SECONDS: f64 = 10.;
const FPS: f64 = 30.;

/// A folder with a clip, removed at the end of the test.
struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        let folder =
            std::env::temp_dir().join(format!("climber-tracker-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&folder).unwrap();
        let picture = format!("testsrc2=size=360x480:rate={FPS}:duration={SECONDS}");
        let made = std::process::Command::new("ffmpeg")
            .args([
                "-v", "error", "-f", "lavfi", "-i", &picture, "-pix_fmt", "yuv420p", "-g", "30",
            ])
            .arg(folder.join("clip.mp4"))
            .status()
            .expect("the tests need the ffmpeg program");
        assert!(made.success());
        Self(folder)
    }
    fn clip(&self) -> PathBuf {
        self.0.join("clip.mp4")
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

/// The test window needs a view of its own type around the app's.
struct Root(Entity<Studio>);

impl Render for Root {
    fn render(&mut self, _: &mut gpui::Window, _: &mut Context<Self>) -> impl IntoElement {
        self.0.clone()
    }
}

struct Window<'a> {
    studio: Entity<Studio>,
    cx: &'a mut VisualTestContext,
}

impl<'a> Window<'a> {
    fn open(folder: &Folder, cx: &'a mut TestAppContext) -> Self {
        // Pictures are decoded on ordinary threads, which the test has to wait for.
        cx.executor().allow_parking();
        cx.update(bind_keys);
        let (data, clip) = (folder.0.join("data"), folder.clip());
        let (root, cx) =
            cx.add_window_view(|window, cx| Root(open_studio(data, Some(clip), window, cx)));
        let studio = root.read_with(cx, |root, _| root.0.clone());
        let mut window = Self { studio, cx };
        window.settle();
        window
    }

    fn read<T>(&self, f: impl FnOnce(&Studio) -> T) -> T {
        self.studio.read_with(self.cx, |studio, _| f(studio))
    }

    fn change(&mut self, f: impl FnOnce(&mut Studio, &mut Context<Studio>)) {
        self.studio.update(self.cx, |studio, cx| {
            f(studio, cx);
            cx.notify()
        });
        self.settle();
    }

    /// Lets the app run until `done`.
    fn wait_until(&mut self, what: &str, done: impl Fn(&Studio, &gpui::App) -> bool) {
        let began = Instant::now();
        loop {
            self.studio.update(self.cx, |_, cx| cx.notify());
            self.cx.executor().advance_clock(Duration::from_millis(100));
            self.cx.run_until_parked();
            if self
                .studio
                .read_with(self.cx, |studio, cx| done(studio, cx))
            {
                return;
            }
            assert!(
                began.elapsed() < Duration::from_secs(30),
                "waited in vain for {what}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Until the picture that was asked for is on screen.
    fn settle(&mut self) {
        self.wait_until("the picture", |studio, _| {
            studio
                .clip
                .as_ref()
                .is_some_and(|clip| clip.player.settled())
        });
    }

    fn press(&mut self, keys: &str) {
        self.cx.simulate_keystrokes(keys);
        self.settle();
    }

    fn drag(&mut self, from: Point<Pixels>, to: Point<Pixels>) {
        self.cx
            .simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
        self.cx
            .simulate_mouse_move(to, MouseButton::Left, Modifiers::none());
        self.cx
            .simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
        self.settle();
    }

    fn assert_time(&self, expected: f64) {
        let time = self.read(Studio::time);
        assert!(
            (time - expected).abs() < 0.6 / FPS,
            "at {time}, expected {expected}"
        );
    }
}

#[gpui::test]
fn keys_and_the_timeline_move_through_the_clip(cx: &mut TestAppContext) {
    let folder = Folder::new();
    let mut window = Window::open(&folder, cx);
    window.assert_time(0.);
    window.press("shift-right");
    window.assert_time(1.);
    window.press("right");
    window.press("right");
    window.assert_time(1. + 2. / FPS);
    window.press("left");
    window.assert_time(1. + 1. / FPS);

    let bar = window.read(|s| s.timeline.get());
    let on_bar = |part: f32| bar.origin + point(bar.size.width * part, bar.size.height / 2.);
    window.drag(on_bar(0.1), on_bar(0.55));
    window.assert_time(5.5);
    window.drag(on_bar(0.5), on_bar(2.));
    window.assert_time(SECONDS - 1. / FPS);
}

#[gpui::test]
fn the_range_is_set_at_the_playhead_and_never_ends_before_it_starts(cx: &mut TestAppContext) {
    let folder = Folder::new();
    let mut window = Window::open(&folder, cx);
    let range = |window: &Window| window.read(|s| (s.project.in_point, s.project.out_point));
    window.change(|s, _| s.seek(2., true));
    window.press("i");
    window.change(|s, _| s.seek(6., true));
    window.press("o");
    let (start, end) = range(&window);
    assert!((start.unwrap() - 2.).abs() < 0.02 && (end.unwrap() - 6.).abs() < 0.02);
    window.change(|s, _| s.seek(8., true));
    window.press("i");
    assert_eq!(
        range(&window).1,
        None,
        "a new start after the end removes the end"
    );
}

#[gpui::test]
fn a_box_drawn_on_the_picture_selects_that_part(cx: &mut TestAppContext) {
    let folder = Folder::new();
    let mut window = Window::open(&folder, cx);
    let area = window.read(|s| s.picture_area.get());
    let on_picture =
        |x: f32, y: f32| area.origin + point(area.size.width * x, area.size.height * y);
    window.drag(on_picture(0.6, 0.5), on_picture(0.4, 0.2));
    let [[x, y], [w, h]] = window.read(|s| s.selection).expect("a selection");
    // Measured from the bottom left corner.
    for (value, expected) in [(x, 0.4), (y, 0.5), (w, 0.2), (h, 0.3)] {
        assert!(
            (value - expected).abs() < 0.01,
            "{value} instead of {expected}"
        );
    }
    window.change(|s, _| s.selection = None);
    window.change(|s, _| s.set_mode(Mode::Cropped));
    window.drag(on_picture(0.6, 0.5), on_picture(0.4, 0.2));
    assert_eq!(
        window.read(|s| s.selection),
        None,
        "only the whole picture can be drawn on"
    );
}

#[gpui::test]
fn sliders_follow_the_mouse(cx: &mut TestAppContext) {
    let folder = Folder::new();
    let mut window = Window::open(&folder, cx);
    let slider = window.read(|s| s.sliders.borrow()[&Slider::Smoothing]);
    window.drag(
        slider.center(),
        slider.center() + point(slider.size.width / 4., px(0.)),
    );
    let smoothing = window.read(|s| s.project.framing.smoothing);
    assert!((smoothing - 1.5).abs() < 0.02, "got {smoothing}");
}

#[gpui::test]
fn work_is_saved_by_itself_and_comes_back(cx: &mut TestAppContext) {
    let folder = Folder::new();
    let saved = folder.0.join("data/Projects");
    {
        let mut window = Window::open(&folder, cx);
        window.change(|s, _| s.frame_with(|f| f.aspect = Aspect::Square));
        std::thread::sleep(Duration::from_millis(1100));
        window.settle();
        assert!(!saved.exists(), "only looking at a clip leaves no file");
        window.change(|s, _| s.seek(3., true));
        window.press("i");
        window.wait_until("the file", |_, _| {
            saved
                .read_dir()
                .is_ok_and(|mut files| files.next().is_some())
        });
        window.change(|s, _| s.finish_saving());
    }
    let window = Window::open(&folder, cx);
    window.read(|s| {
        assert_eq!(s.project.framing.aspect, Aspect::Square);
        assert!((s.project.in_point.unwrap() - 3.).abs() < 0.02);
    });
}

#[gpui::test]
fn an_export_reports_its_end_and_quitting_during_one_asks_first(cx: &mut TestAppContext) {
    let folder = Folder::new();
    let mut window = Window::open(&folder, cx);
    let (first, second) = (folder.0.join("first.mov"), folder.0.join("second.mov"));
    let may_quit = |window: &mut Window| {
        let studio = window.studio.clone();
        window
            .cx
            .update(|window, cx| studio.update(cx, |s, cx| s.may_quit(window, cx)))
    };
    assert!(may_quit(&mut window));

    window.change(|s, cx| s.export_to(first.clone(), true, cx));
    assert!(!may_quit(&mut window), "an export is running");
    window.cx.simulate_prompt_answer("Keep Exporting");
    window.wait_until("the export", |s, cx| !s.queue.read(cx).is_running());
    assert_eq!(window.read(|s| s.status.clone()), "Exported first.mov.");
    assert!(is_playable(&first));
    assert!(may_quit(&mut window));

    window.change(|s, cx| s.export_to(second.clone(), false, cx));
    assert!(!second.exists(), "only lined up");
    assert!(may_quit(&mut window), "nothing is running");
}

#[gpui::test]
fn an_export_never_replaces_the_original(cx: &mut TestAppContext) {
    let folder = Folder::new();
    let mut window = Window::open(&folder, cx);
    let before = std::fs::read(folder.clip()).unwrap();
    window.change(|s, _| s.set(|p| p.codec = Codec::H264));
    window.change(|s, cx| s.export_to(folder.clip(), true, cx));
    window.wait_until("the export", |s, cx| !s.queue.read(cx).is_running());
    assert_eq!(std::fs::read(folder.clip()).unwrap(), before);
    assert!(window.read(|s| s.status.contains("original")));
}

fn is_playable(file: &Path) -> bool {
    climber_tracker::source::Source::open(file, true, false)
        .and_then(|mut source| Ok(source.next(0.)?.is_some()))
        .unwrap_or(false)
}
