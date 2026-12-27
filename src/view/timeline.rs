//! The bar under the picture: playing, stepping, and where the climber was seen.

use super::controls::*;
use crate::studio::{Drag, Studio, clock};
use climber_tracker::coverage::Kind;
use gpui::{
    Bounds, Context, Div, MouseButton, MouseDownEvent, Stateful, black, canvas, div, fill, point,
    prelude::*, px, rgb, rgba, size, white,
};

impl Studio {
    fn timeline_view(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let (now, duration, (start, end)) = (self.time(), self.duration().max(0.01), self.range());
        let trimmed = self.project.in_point.is_some() || self.project.out_point.is_some();
        let (coverage, slow, place) = (
            self.coverage.clone(),
            self.project.slow.clone(),
            self.timeline.clone(),
        );
        let pins: Vec<f64> = self.project.pins.iter().map(|p| p.time).collect();
        let marking = self.slow_start;
        let draw = canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                place.set(bounds);
                let x = |t: f64| {
                    bounds.origin.x + bounds.size.width * (t / duration).clamp(0., 1.) as f32
                };
                let mut strip = |a: f64, b: f64, y: f32, height: f32, colour: gpui::Rgba| {
                    let b = Bounds {
                        origin: point(x(a), bounds.origin.y + px(y)),
                        size: size((x(b) - x(a)).max(px(1.)), px(height)),
                    };
                    window.paint_quad(fill(b, colour));
                };
                strip(0., duration, 4., 4., rgba(0x80808040));
                let mut accent = rgb(ACCENT);
                if !trimmed {
                    accent.a = 0.4
                }
                strip(start, end, 4., 4., accent);
                strip(0., duration, 11., 8., rgba(0x80808026));
                // Short gaps last, so that they stay visible on a long clip.
                for last in [false, true] {
                    for c in &coverage {
                        if matches!(c.kind, Kind::Guessed | Kind::Lost) != last {
                            continue;
                        }
                        strip(
                            c.start,
                            c.end,
                            11.,
                            8.,
                            match c.kind {
                                Kind::Seen => rgb(GREEN),
                                Kind::Guessed => rgb(YELLOW),
                                Kind::Lost => rgb(RED),
                                Kind::Absent => rgba(0x80808080),
                            },
                        );
                    }
                }
                for s in &slow {
                    strip(s.start, s.end, 21., 3., rgb(PURPLE))
                }
                if let Some(from) = marking {
                    strip(from.min(now), from.max(now), 21., 3., rgba(0xbf5af299))
                }
                for t in pins {
                    let dot = Bounds::centered_at(
                        point(x(t), bounds.origin.y + px(15.)),
                        size(px(7.), px(7.)),
                    );
                    window.paint_quad(
                        fill(dot, white())
                            .corner_radii(px(3.5))
                            .border_widths(px(1.))
                            .border_color(black()),
                    );
                }
                window.paint_quad(
                    fill(
                        Bounds {
                            origin: point(x(now) - px(1.5), bounds.origin.y),
                            size: size(px(3.), px(26.)),
                        },
                        white(),
                    )
                    .corner_radii(px(1.5)),
                );
            },
        )
        .size_full();
        div().id("timeline").h(px(26.)).flex_1().cursor_pointer().child(draw)
            .tooltip(tip("Green: climber seen. Yellow: short gap, bridged. Red: lost. Grey: not in the picture. Dots: your selections. Purple: slow motion."))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, event: &MouseDownEvent, _, cx| {
                this.drag = Some(Drag::Scrub);
                this.dragged(event.position, true, cx);
            }))
    }

    pub(super) fn transport(&self, cx: &mut Context<Self>) -> Div {
        let (open, free) = (self.clip.is_some(), self.clip.is_some() && !self.is_busy());
        let playing = self.clip.as_ref().is_some_and(|c| c.player.is_playing());
        let problems = self.coverage.iter().any(|c| c.kind == Kind::Lost);
        row()
            .p_2()
            .gap_2()
            .child(
                button(cx, "back", "‹", open, |this, _, _| this.step(-1))
                    .tooltip(tip("One frame back (←). With Shift, one second.")),
            )
            .child(
                button(
                    cx,
                    "play",
                    if playing { "Pause" } else { "Play" },
                    open,
                    |this, _, _| this.toggle_play(),
                )
                .w(px(58.))
                .text_center()
                .tooltip(tip("Play or pause (Space)")),
            )
            .child(
                button(cx, "on", "›", open, |this, _, _| this.step(1))
                    .tooltip(tip("One frame on (→). With Shift, one second.")),
            )
            .child(if open {
                self.timeline_view(cx).into_any_element()
            } else {
                div().flex_1().h(px(26.)).into_any_element()
            })
            .child(
                button(cx, "lost", "Next lost", free && problems, |this, _, _| {
                    this.next_problem()
                })
                .tooltip(tip("Go to the next place where the climber was lost (N)")),
            )
            .child(
                button(cx, "in", "In", free, |this, _, _| this.set_in())
                    .tooltip(tip("Start the range here (I)")),
            )
            .child(
                button(cx, "out", "Out", free, |this, _, _| this.set_out())
                    .tooltip(tip("End the range here (O)")),
            )
            .child(
                div()
                    .w(px(130.))
                    .flex_none()
                    .text_right()
                    .text_color(rgb(DIM))
                    .child(format!(
                        "{} / {}",
                        clock(self.time()),
                        clock(self.duration())
                    )),
            )
    }
}
