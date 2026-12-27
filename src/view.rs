//! The window: picture, timeline and settings.

mod controls;
mod picture;
mod sidebar;
mod timeline;

use crate::studio::{Drag, Mode, Studio};
use controls::*;
use gpui::{
    Context, DispatchPhase, ExternalPaths, KeyDownEvent, MouseButton, MouseMoveEvent, MouseUpEvent,
    Pixels, Point, Render, Window, canvas, div, prelude::*, px, rgb,
};

impl Studio {
    /// The mouse moved while its button is down, or was let go.
    fn dragged(&mut self, at: Point<Pixels>, down: bool, cx: &mut Context<Self>) {
        match self.drag {
            None => return,
            Some(Drag::Scrub) => self.scrub(at, !down),
            Some(Drag::Slider(slider)) => {
                let place = self.sliders.borrow().get(&slider).copied();
                if let Some(b) = place {
                    self.slide(slider, ((at.x - b.origin.x) / b.size.width) as f64)
                }
            }
            Some(Drag::Box { from, .. }) if down => self.drag = Some(Drag::Box { from, to: at }),
            Some(Drag::Box { from, .. }) => {
                let area = self.picture_area.get();
                let part = |p: Point<Pixels>| {
                    (
                        ((p.x - area.origin.x) / area.size.width) as f64,
                        1. - ((p.y - area.origin.y) / area.size.height) as f64,
                    )
                };
                let (a, b) = (part(from), part(at));
                if (at.x - from.x).abs() > px(8.) && (at.y - from.y).abs() > px(8.) {
                    let edge = |v: f64| v.clamp(0., 1.);
                    let (l, r, low, high) = (
                        edge(a.0.min(b.0)),
                        edge(a.0.max(b.0)),
                        edge(a.1.min(b.1)),
                        edge(a.1.max(b.1)),
                    );
                    self.pause();
                    self.selection = Some([[l, low], [r - l, high - low]]);
                } else {
                    self.drag = None;
                    self.pick(a.0, a.1, cx);
                }
            }
        }
        if !down {
            self.drag = None
        }
        cx.notify();
    }

    /// Follows the mouse while it drags something, also outside the window, where elements get no events.
    fn follow_drag(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let dragging = self.drag.is_some();
        let studio = cx.entity();
        canvas(
            |_, _, _| (),
            move |_, _, window, _| {
                if !dragging {
                    return;
                }
                let released = studio.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble {
                        studio.update(cx, |studio, cx| {
                            studio.dragged(event.position, event.dragging(), cx)
                        })
                    }
                });
                window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble && event.button == MouseButton::Left {
                        released.update(cx, |studio, cx| studio.dragged(event.position, false, cx))
                    }
                });
            },
        )
        .absolute()
        .size_0()
    }

    fn key(&mut self, event: &KeyDownEvent) -> bool {
        let m = event.keystroke.modifiers;
        if self.clip.is_none() || m.control || m.platform || m.alt {
            return false;
        }
        let free = !self.is_busy();
        match event.keystroke.key.as_str() {
            "space" => {
                if !event.is_held {
                    self.toggle_play()
                }
            }
            "left" if m.shift => {
                let t = self.time();
                self.seek(t - 1., true)
            }
            "right" if m.shift => {
                let t = self.time();
                self.seek(t + 1., true)
            }
            "left" => self.step(-1),
            "right" => self.step(1),
            "i" if free => self.set_in(),
            "o" if free => self.set_out(),
            "n" if free => self.next_problem(),
            _ => return false,
        }
        true
    }
}

impl Render for Studio {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.check_space();
        if let Some(clip) = &mut self.clip {
            clip.player.tick();
            for image in clip.player.stale.drain(..) {
                if let Err(error) = window.drop_image(image) {
                    log::error!("could not free a picture: {error}")
                }
            }
            if clip.player.is_playing() || !clip.player.settled() {
                window.request_animation_frame()
            }
        }
        let title = self.clip.as_ref().map_or("Climber Tracker".into(), |c| {
            c.path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        });
        window.set_window_title(&title);
        let free = self.clip.is_some();
        div()
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .bg(rgb(BACK))
            .text_color(rgb(TEXT))
            .text_sm()
            .on_key_down(cx.listener(|this, event, _, cx| {
                if this.key(event) {
                    cx.stop_propagation();
                    cx.notify()
                }
            }))
            .on_action(cx.listener(|this, _: &crate::Open, _, cx| this.ask_for_video(cx)))
            .on_action(cx.listener(|this, _: &crate::Track, _, cx| {
                if this.clip.is_none() || this.selection.is_none() {
                    return;
                }
                if this.can_correct() {
                    this.correct(cx)
                } else {
                    this.track(cx)
                }
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &crate::Export, _, cx| {
                if this.clip.is_some() && !this.is_busy() {
                    this.ask_to_export(true, cx)
                }
            }))
            .on_drop(cx.listener(|this, files: &ExternalPaths, _, cx| {
                if let Some(file) = files.paths().first() {
                    this.open(file);
                    cx.notify()
                }
            }))
            .child(self.follow_drag(cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .child(
                        row()
                            .p_2()
                            .justify_between()
                            .child(button(cx, "open", "Open…", true, |this, _, cx| {
                                this.ask_for_video(cx)
                            }))
                            .child(choice(
                                cx,
                                "mode",
                                "",
                                &[(Mode::Source, "Source"), (Mode::Cropped, "Cropped")],
                                self.mode,
                                free,
                                |this, v| this.set_mode(v),
                            ))
                            .child(div().w(px(60.))),
                    )
                    .child(div().flex_1().min_h_0().child(self.picture(cx)))
                    .child(self.transport(cx)),
            )
            .child(
                div()
                    .w(px(330.))
                    .flex_none()
                    .h_full()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .id("side")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .p_2()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .children(self.sections(cx).into_iter().map(|s| s.flex_none())),
                    )
                    .child(
                        div()
                            .p_3()
                            .border_t_1()
                            .border_color(rgb(CONTROL))
                            .text_xs()
                            .child(self.status.clone()),
                    ),
            )
    }
}
