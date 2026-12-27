//! The settings beside the picture, in the order in which they are used.

use super::controls::*;
use crate::{
    queue::State,
    studio::{Mode, Slider, Studio, clock},
};
use climber_tracker::{
    analysis::Detail,
    framing::{Aspect, Quality},
    project::Codec,
    timing::Rate,
};
use gpui::{Context, Div, div, prelude::*, rgb};

impl Studio {
    pub(super) fn sections(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let mut sections = vec![
            self.range_section(cx),
            self.select_section(cx),
            self.climbs_section(cx),
            self.framing_section(cx),
            self.lens_section(cx),
            self.slow_section(cx),
            self.look_section(cx),
            self.export_section(cx),
        ];
        sections.extend(self.queue_section(cx));
        sections
    }

    fn range_section(&self, cx: &mut Context<Self>) -> Div {
        let p = &self.project;
        let free = self.is_ready();
        let (start, end) = self.range();
        let trimmed = p.in_point.is_some() || p.out_point.is_some();

        section("1 · Range")
            .child(
                row()
                    .justify_between()
                    .child(format!("In  {}", clock(start)))
                    .child(format!("Out  {}", clock(end))),
            )
            .child(note(if trimmed {
                format!(
                    "Tracking stops at the out point. Export covers only this range ({}).",
                    clock(end - start)
                )
            } else {
                "Whole clip. Press I and O to set in and out points.".into()
            }))
            .child(
                row()
                    .child(button(cx, "go-in", "Go to In", free, |this, _, _| {
                        let t = this.range().0;
                        this.seek(t, true)
                    }))
                    .child(button(
                        cx,
                        "clear-range",
                        "Clear range",
                        free && trimmed,
                        |this, _, _| this.clear_range(),
                    )),
            )
    }

    fn select_section(&self, cx: &mut Context<Self>) -> Div {
        let p = &self.project;
        let free = self.is_ready();
        let mut select = section("2 · Select the climber")
            .child(note("Pause on a frame, then click the climber. If they aren't picked up, drag a box around them."))
            .child(choice(cx, "detail", "Analysis", &[(Detail::Fast, "Fast"), (Detail::Precise, "Precise")], self.detail, !self.is_busy(), |this, v| this.detail = v))
            .child(choice(cx, "follow", "Follow", &[(false, "Only them"), (true, "Then the next")], p.follow_next_climber, !self.is_busy(), |this, v| this.set(|p| p.follow_next_climber = v)));
        if let Some(work) = &self.work {
            let part = work.progress();
            select = select
                .child(if part > 0. {
                    format!("{} {:.0}%", work.label, part * 100.)
                } else {
                    format!("{}…", work.label)
                })
                .child(bar(part))
                .child(row().child(button(cx, "stop", "Stop", true, |this, _, _| this.stop())));
        } else {
            let (chosen, correct) = (free && self.selection.is_some(), self.can_correct());
            if correct {
                select = select
                    .child(primary(button(
                        cx,
                        "correct",
                        "Follow this person from here",
                        chosen,
                        |this, _, cx| this.correct(cx),
                    )))
                    .child(note(
                        "Corrects the track without analysing the video again.",
                    ))
                    .child(
                        row()
                            .child(button(
                                cx,
                                "again",
                                "Analyse again from here",
                                chosen,
                                |this, _, cx| this.track(cx),
                            ))
                            .child(button(
                                cx,
                                "clear",
                                "Clear",
                                free && !p.samples.is_empty(),
                                |this, _, _| this.clear_track(),
                            )),
                    );
            } else {
                select = select.child(
                    row()
                        .child(primary(button(
                            cx,
                            "track",
                            "Track from here",
                            chosen,
                            |this, _, cx| this.track(cx),
                        )))
                        .child(button(
                            cx,
                            "clear",
                            "Clear",
                            free && !p.samples.is_empty(),
                            |this, _, _| this.clear_track(),
                        )),
                );
            }
            if p.pins.len() > 1 {
                select = select.children(
                    p.pins
                        .iter()
                        .enumerate()
                        .map(|(i, pin)| {
                            let time = pin.time;
                            row()
                                .justify_between()
                                .child(button(
                                    cx,
                                    ("pin", i),
                                    clock(time),
                                    free,
                                    move |this, _, _| {
                                        this.set_mode(Mode::Source);
                                        this.seek(time, true)
                                    },
                                ))
                                .child(
                                    button(cx, ("unpin", i), "×", free, move |this, _, cx| {
                                        this.remove_pin(time, cx)
                                    })
                                    .tooltip(tip("Remove this selection")),
                                )
                        })
                        .collect::<Vec<_>>(),
                );
            }
        }
        select
    }

    fn climbs_section(&self, cx: &mut Context<Self>) -> Div {
        let p = &self.project;
        let free = self.is_ready();
        let mut climbs = section("Climbs").child(row().child(button(
            cx,
            "find",
            "Find climbs in the range",
            free,
            |this, _, cx| this.find_climbs(cx),
        )));
        if p.climbs.is_empty() {
            climbs = climbs.child(note(
                "Lists every climb by anyone, so you can export each as its own file.",
            ));
        } else {
            climbs = climbs.children(p.climbs.iter().enumerate().map(|(i, climb)| {
                let shown = climb.clone();
                row().justify_between().child(format!("{}. {} – {}", i + 1, clock(climb.start), clock(climb.end)))
                    .child(button(cx, ("show", i), "Show", free, move |this, _, cx| this.show(&shown, cx)).tooltip(tip("Trim to this climb and follow this climber. Replaces the current selection.")))
            }).collect::<Vec<_>>());
            let label = if p.climbs.len() == 1 {
                "Export this climb…".into()
            } else {
                format!("Export all {} climbs…", p.climbs.len())
            };
            climbs = climbs.child(row().child(button(
                cx,
                "export-climbs",
                label,
                free,
                |this, _, cx| this.export_climbs(cx),
            )));
        }
        climbs
    }

    fn framing_section(&self, cx: &mut Context<Self>) -> Div {
        let p = &self.project;
        let free = self.is_ready();
        let mut framing = section("3 · Framing")
            .child(choice(
                cx,
                "aspect",
                "Output",
                &Aspect::ALL,
                p.framing.aspect,
                free,
                |this, v| this.frame_with(|f| f.aspect = v),
            ))
            .child(check(
                cx,
                "auto",
                "Automatic zoom",
                p.framing.auto_zoom,
                free,
                |this, v| this.frame_with(|f| f.auto_zoom = v),
            ));
        framing = if p.framing.auto_zoom {
            framing.child(self.slider(cx, "Climber size", Slider::ClimberSize, free)).child(note("Share of the picture height. Stops zooming in before the picture drops below 1080p detail."))
        } else {
            framing.child(self.slider(cx, "Zoom", Slider::Zoom, free))
        };
        framing.child(self.slider(cx, "Smoothing", Slider::Smoothing, free)).child(self.slider(cx, "Headroom", Slider::Headroom, free))
            .child(note("Smoothing is how slowly the virtual camera reacts. Headroom moves the climber down in the frame to leave space above."))
    }

    fn lens_section(&self, cx: &mut Context<Self>) -> Div {
        let p = &self.project;
        let free = self.is_ready();
        section("Lens correction").child(self.slider(cx, "Amount", Slider::Lens, free))
            .child(check(cx, "grid", "Show grid in Cropped view", self.grid, free, |this, v| this.grid = v))
            .child(row().child(button(cx, "straight", "Reset", free && p.framing.lens != 0., |this, _, _| this.frame_with(|f| f.lens = 0.))))
            .child(note("In Cropped view, turn this up until edges that should be straight are straight. Leave it at 0 for clips the camera already corrected."))
    }

    fn slow_section(&self, cx: &mut Context<Self>) -> Div {
        let p = &self.project;
        let free = self.is_ready();
        let mut slow = section("Slow motion").child(
            row()
                .child(button(
                    cx,
                    "slow",
                    if self.slow_start.is_none() {
                        "Start slow part here"
                    } else {
                        "End slow part here"
                    },
                    free,
                    |this, _, _| this.mark_slow(),
                ))
                .when(self.slow_start.is_some(), |d| {
                    d.child(button(cx, "no-slow", "Cancel", free, |this, _, _| {
                        this.slow_start = None
                    }))
                }),
        );
        if let Some(from) = self.slow_start {
            slow = slow.child(note(format!(
                "Starts at {}. Move to where it should end.",
                clock(from)
            )))
        }
        slow = slow.children(
            p.slow
                .iter()
                .enumerate()
                .map(|(i, s)| {
                    let (id, from) = (s.id.clone(), s.start);
                    row()
                        .justify_between()
                        .child(button(
                            cx,
                            ("slow-part", i),
                            format!("{} – {}", clock(s.start), clock(s.end)),
                            free,
                            move |this, _, _| this.seek(from, true),
                        ))
                        .child(
                            button(cx, ("unslow", i), "×", free, move |this, _, _| {
                                this.remove_slow(&id)
                            })
                            .tooltip(tip("Remove this slow part")),
                        )
                })
                .collect::<Vec<_>>(),
        );
        if !p.slow.is_empty() {
            slow = slow.child(choice(
                cx,
                "speed",
                "Slower",
                &[(2., "2×"), (2.5, "2.5×"), (4., "4×")],
                p.slowdown,
                free,
                |this, v| this.set(|p| p.slowdown = v),
            ));
            let fps = self.clip.as_ref().map_or(60., |c| c.player.info.fps);
            let out = match p.rate {
                Rate::Source => fps,
                Rate::Fps30 => 30.,
                Rate::Fps24 => 24.,
            };
            if fps / p.slowdown < out * 0.98 {
                slow = slow.child(note("The clip has too few frames for this at the chosen frame rate, so some will repeat. 2.5× at 24 is smooth for a 60 fps clip.").text_color(rgb(0xff9f0a)));
            }
        }
        slow
    }

    fn look_section(&self, cx: &mut Context<Self>) -> Div {
        let p = &self.project;
        let free = self.is_ready();
        let mut look = section("Look").child(check(
            cx,
            "skeleton",
            "Draw skeleton",
            p.skeleton,
            free && self.skeleton_usable,
            |this, v| {
                this.project.skeleton = v;
                this.look_changed()
            },
        ));
        if !self.skeleton_usable {
            look = look.child(note(
                "The skeleton needs a track made with Precise analysis.",
            ))
        }
        look = match &self.lut {
            Some(lut) => look
                .child(row().justify_between().child(div().min_w_0().truncate().child(lut.name.clone())).child(div().flex_none().text_color(rgb(DIM)).child(format!("{}³", lut.size))))
                .child(self.slider(cx, "Intensity", Slider::Intensity, !self.is_busy()))
                .child(row().child(button(cx, "lut", "Change…", !self.is_busy(), |this, _, cx| this.ask_for_lut(cx))).child(button(cx, "no-lut", "Remove", !self.is_busy(), |this, _, _| this.remove_lut()))),
            None => look.child(row().child(button(cx, "lut", "Load LUT…", !self.is_busy(), |this, _, cx| this.ask_for_lut(cx))))
                .child(note("A 3D .cube LUT, such as DJI's D-Log M to Rec.709. Applied in preview and export.")),
        };
        look
    }

    fn export_section(&self, cx: &mut Context<Self>) -> Div {
        let p = &self.project;
        let free = self.is_ready();
        let (w, h) = self.output_size();
        section("4 · Export")
            .child(choice(cx, "quality", "Size", &Quality::ALL, p.quality, free, |this, v| this.set(|p| p.quality = v)))
            .child(note("Native crop keeps every pixel of the clip and exports faster than 4K, which only enlarges it."))
            .child(choice(cx, "codec", "Format", &Codec::ALL, p.codec, free, |this, v| this.set(|p| p.codec = v)))
            .child(choice(cx, "rate", "Frame rate", &Rate::ALL, p.rate, free, |this, v| this.set(|p| p.rate = v)))
            .when(self.clip.is_some(), |d| d.child(note(format!("{w} × {h}, .{}, sound kept", p.codec.extension()))))
            .child(row().child(primary(button(cx, "export", "Export…", free, |this, _, cx| this.ask_to_export(true, cx))))
                .child(button(cx, "enqueue", "Add to queue…", free, |this, _, cx| this.ask_to_export(false, cx))))
    }

    fn queue_section(&self, cx: &mut Context<Self>) -> Option<Div> {
        let queue = self.queue.read(cx);
        if queue.items.is_empty() {
            return None;
        }
        let (running, waiting, finished, part) = (
            queue.is_running(),
            queue.waiting(),
            queue.finished(),
            queue.progress(),
        );
        let items: Vec<_> = queue
            .items
            .iter()
            .map(|i| (i.id, i.request.output.clone(), i.state.clone()))
            .collect();
        let rows = items
            .into_iter()
            .map(|(id, file, state)| {
                let name = file
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                let left = div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().truncate().child(name))
                    .child(match &state {
                        State::Waiting => note("Waiting"),
                        State::Running => div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(note(format!("Exporting {:.0}%", part * 100.)))
                            .child(bar(part)),
                        State::Done => note("Done").text_color(rgb(GREEN)),
                        State::Failed(why) => note(format!("Failed: {why}")).text_color(rgb(RED)),
                    });
                row().child(left).child(if state == State::Done {
                    button(cx, ("reveal", id), "Show", true, move |_, _, cx| {
                        cx.reveal_path(&file)
                    })
                    .tooltip(tip("Show the file in its folder"))
                } else {
                    button(cx, ("remove", id), "×", true, move |this, _, cx| {
                        this.queue.update(cx, |q, cx| {
                            q.remove(id);
                            cx.notify()
                        })
                    })
                    .tooltip(tip("Remove from the queue"))
                })
            })
            .collect::<Vec<_>>();
        Some(
            section("Export queue").children(rows).child(
                row()
                    .child(button(
                        cx,
                        "start",
                        "Start",
                        !running && waiting,
                        |this, _, cx| this.queue.update(cx, |q, cx| q.start(cx)),
                    ))
                    .child(button(
                        cx,
                        "sweep",
                        "Clear finished",
                        finished,
                        |this, _, cx| {
                            this.queue.update(cx, |q, cx| {
                                q.clear_finished();
                                cx.notify()
                            })
                        },
                    )),
            ),
        )
    }
}
