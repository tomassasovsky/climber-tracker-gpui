//! Drives the app from a script in a window beside the screen, with real clicks and keys, to check and measure it
//! without a person at the mouse:
//!
//! DEMO="seek 300; click 400 300; press cmd-t; shot picture.png" cargo run --release --features demo -- clip.mp4

use crate::studio::{Mode, Slider, Studio, default_data};
use gpui::{
    AnyWindowHandle, Entity, Modifiers, MouseButton, VisualTestAppContext, WindowHandle, point, px,
    size,
};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

struct Driver {
    cx: VisualTestAppContext,
    window: AnyWindowHandle,
    studio: Entity<Studio>,
}

pub fn run(script: &str, file: Option<PathBuf>) {
    let mut cx = VisualTestAppContext::new(gpui_platform::current_platform(false));
    let window: WindowHandle<Studio> = cx
        .open_offscreen_window(size(px(1280.), px(860.)), |window, cx| {
            crate::bind_keys(cx);
            crate::open_studio(default_data(), file, window, cx)
        })
        .expect("a window");
    let studio = window.entity(&cx).expect("just opened");
    let mut d = Driver {
        cx,
        window: window.into(),
        studio,
    };
    d.settle();
    for line in script.split(';') {
        let words: Vec<&str> = line.split_whitespace().collect();
        let Some((&name, rest)) = words.split_first() else {
            continue;
        };
        let n = |i: usize| {
            rest.get(i)
                .and_then(|w| w.parse::<f64>().ok())
                .unwrap_or(0.)
        };
        let at = |i: usize| point(px(n(i) as f32), px(n(i + 1) as f32));
        let began = Instant::now();
        match name {
            "wait" => d.turn(n(0)),
            "click" => d.cx.simulate_click(d.window, at(0), Modifiers::none()),
            "press" => d.cx.simulate_keystrokes(d.window, rest[0]),
            "drag" => {
                d.cx.simulate_mouse_down(d.window, at(0), MouseButton::Left, Modifiers::none());
                for i in 1..=10 {
                    let part = |a: f64, b: f64| px((a + (b - a) * i as f64 / 10.) as f32);
                    d.cx.simulate_mouse_move(
                        d.window,
                        point(part(n(0), n(2)), part(n(1), n(3))),
                        Some(MouseButton::Left),
                        Modifiers::none(),
                    );
                    d.turn(0.03);
                }
                d.cx.simulate_mouse_up(d.window, at(2), MouseButton::Left, Modifiers::none());
            }
            "play" => {
                d.with(|s| s.toggle_play());
                d.turn(n(0));
                d.with(|s| s.pause())
            }
            "shot" => {
                d.turn(0.1);
                d.cx.capture_screenshot(d.window)
                    .expect("a picture")
                    .save(rest[0])
                    .expect("saved")
            }
            "seek" => d.with(|s| s.seek(n(0), true)),
            "source" => d.with(|s| s.set_mode(Mode::Source)),
            "cropped" => d.with(|s| s.set_mode(Mode::Cropped)),
            "track" => d.studio.clone().update(&mut d.cx, |s, cx| s.track(cx)),
            "climbs" => d
                .studio
                .clone()
                .update(&mut d.cx, |s, cx| s.find_climbs(cx)),
            "export-climbs" => d
                .studio
                .clone()
                .update(&mut d.cx, |s, cx| s.export_climbs_to(rest[0].into(), cx)),
            "export" => d
                .studio
                .clone()
                .update(&mut d.cx, |s, cx| s.export_to(rest[0].into(), true, cx)),
            "range" => d.with(|s| s.set(|p| (p.in_point, p.out_point) = (Some(n(0)), Some(n(1))))),
            "lens" => d.with(|s| s.frame_with(|f| f.lens = n(0))),
            "intensity" => d.with(|s| s.slide(Slider::Intensity, n(0))),
            "lut" => d.with(|s| s.load_lut(Path::new(&rest.join(" ")))),
            other => panic!("unknown step {other}"),
        }
        d.settle();
        d.with(|s| {
            println!(
                "{}: {:.2} s, at {:.2}, selected {:?}. {}",
                line.trim(),
                began.elapsed().as_secs_f32(),
                s.time(),
                s.selection,
                s.status
            )
        });
    }
    d.with(|s| {
        s.save_now();
        s.finish_saving()
    });
    std::process::exit(0);
}

impl Driver {
    fn with<R>(&mut self, f: impl FnOnce(&mut Studio) -> R) -> R {
        self.studio.clone().update(&mut self.cx, |s, cx| {
            let r = f(s);
            cx.notify();
            r
        })
    }
    /// One refresh of the screen.
    fn frame(&mut self) {
        let began = Instant::now();
        self.with(|_| ());
        self.cx.run_until_parked();
        std::thread::sleep(Duration::from_micros(8333).saturating_sub(began.elapsed()));
        self.cx.advance_clock(began.elapsed());
    }
    fn turn(&mut self, seconds: f64) {
        let began = Instant::now();
        while began.elapsed().as_secs_f64() < seconds {
            self.frame()
        }
    }
    /// Until the picture has arrived and all work and exports are done.
    fn settle(&mut self) {
        loop {
            self.frame();
            let studio = self.studio.clone();
            let app = self.cx.app.borrow();
            let s = studio.read(&app);
            if s.work.is_none()
                && !s.queue.read(&app).is_running()
                && s.clip.as_ref().is_none_or(|c| c.player.settled())
            {
                break;
            }
        }
        self.frame();
    }
}
