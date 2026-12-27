//! Colours, and the buttons, choices and sliders that the window is made of.

use crate::studio::{Drag, Slider, Studio};
use gpui::{
    App, Bounds, Context, Div, ElementId, MouseButton, MouseDownEvent, Pixels, Render,
    SharedString, Stateful, Window, canvas, div, fill, point, prelude::*, px, rgb, size, white,
};

pub(super) const BACK: u32 = 0x1b1b1e;
pub(super) const PANEL: u32 = 0x232327;
pub(super) const CONTROL: u32 = 0x3a3a40;
pub(super) const HOVER: u32 = 0x4a4a52;
pub(super) const TEXT: u32 = 0xececee;
pub(super) const DIM: u32 = 0x9d9da6;
pub(super) const ACCENT: u32 = 0x3b82f6;
pub(super) const GREEN: u32 = 0x34c759;
pub(super) const YELLOW: u32 = 0xffd60a;
pub(super) const RED: u32 = 0xff453a;
pub(super) const PURPLE: u32 = 0xbf5af2;

struct Tip(SharedString);
impl Render for Tip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .max_w(px(280.))
            .px_2()
            .py_1()
            .rounded_md()
            .bg(rgb(CONTROL))
            .text_color(rgb(TEXT))
            .text_xs()
            .child(self.0.clone())
    }
}
pub(super) fn tip(text: &'static str) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView {
    move |_, cx| cx.new(|_| Tip(text.into())).into()
}

pub(super) fn note(text: impl Into<SharedString>) -> Div {
    div().text_xs().text_color(rgb(DIM)).child(text.into())
}
pub(super) fn row() -> Div {
    div().flex().items_center().gap_2()
}
pub(super) fn section(title: &'static str) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .p_3()
        .rounded_lg()
        .bg(rgb(PANEL))
        .child(div().font_weight(gpui::FontWeight::SEMIBOLD).child(title))
}
pub(super) fn bar(part: f32) -> Div {
    div()
        .h(px(6.))
        .w_full()
        .rounded_full()
        .bg(rgb(CONTROL))
        .child(
            div()
                .h_full()
                .rounded_full()
                .bg(rgb(ACCENT))
                .w(gpui::relative(part.clamp(0., 1.))),
        )
}

/// A button; without `on` it is grey and does nothing.
pub(super) fn button(
    cx: &mut Context<Studio>,
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    on: bool,
    act: impl Fn(&mut Studio, &mut Window, &mut Context<Studio>) + 'static,
) -> Stateful<Div> {
    let plain = div()
        .id(id)
        .px_2p5()
        .py_1()
        .rounded_md()
        .bg(rgb(CONTROL))
        .flex_none()
        .whitespace_nowrap()
        .child(label.into());
    if !on {
        return plain.opacity(0.4);
    }
    plain
        .hover(|s| s.bg(rgb(HOVER)))
        .cursor_pointer()
        .on_click(cx.listener(move |this, _, window, cx| {
            act(this, window, cx);
            cx.notify()
        }))
}
pub(super) fn primary(button: Stateful<Div>) -> Stateful<Div> {
    button.bg(rgb(ACCENT)).hover(|s| s.bg(rgb(0x5b9bff)))
}

/// One of several options, all visible.
pub(super) fn choice<T: Copy + PartialEq + 'static>(
    cx: &mut Context<Studio>,
    id: &'static str,
    title: &'static str,
    options: &[(T, &'static str)],
    now: T,
    on: bool,
    set: impl Fn(&mut Studio, T) + Copy + 'static,
) -> Div {
    let options = options
        .iter()
        .enumerate()
        .map(|(i, &(value, label))| {
            let chosen = value == now;
            let option = div()
                .id((id, i))
                .px_2()
                .py_0p5()
                .rounded_sm()
                .child(label)
                .when(chosen, |d| d.bg(rgb(if on { ACCENT } else { HOVER })));
            if !on || chosen {
                return option;
            }
            option
                .cursor_pointer()
                .hover(|s| s.bg(rgb(HOVER)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    set(this, value);
                    cx.notify()
                }))
        })
        .collect::<Vec<_>>();
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_1()
        .when(!on, |d| d.opacity(0.5))
        .when(!title.is_empty(), |d| d.child(div().child(title)))
        .child(
            div()
                .flex()
                .p_0p5()
                .rounded_md()
                .bg(rgb(CONTROL))
                .children(options),
        )
}

pub(super) fn check(
    cx: &mut Context<Studio>,
    id: &'static str,
    label: &'static str,
    value: bool,
    on: bool,
    set: impl Fn(&mut Studio, bool) + 'static,
) -> Stateful<Div> {
    let mark = div()
        .size(px(14.))
        .rounded_sm()
        .flex()
        .items_center()
        .justify_center()
        .text_xs()
        .bg(rgb(if value { ACCENT } else { CONTROL }))
        .when(value, |d| d.child("✓"));
    let all = div()
        .id(id)
        .flex()
        .items_center()
        .gap_2()
        .child(mark)
        .child(label);
    if !on {
        return all.opacity(0.5);
    }
    all.cursor_pointer()
        .on_click(cx.listener(move |this, _, _, cx| {
            set(this, !value);
            cx.notify()
        }))
}

impl Studio {
    pub(super) fn slider(
        &self,
        cx: &mut Context<Self>,
        title: &'static str,
        slider: Slider,
        on: bool,
    ) -> Div {
        let value = slider.of(&self.project);
        let (low, high) = slider.range();
        let part = ((value - low) / (high - low)).clamp(0., 1.) as f32;
        let places = self.sliders.clone();
        let track = canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                places.borrow_mut().insert(slider, bounds);
                let middle = bounds.center().y;
                let line = |width: Pixels| Bounds {
                    origin: point(bounds.origin.x, middle - px(2.)),
                    size: size(width, px(4.)),
                };
                window.paint_quad(fill(line(bounds.size.width), rgb(CONTROL)).corner_radii(px(2.)));
                window.paint_quad(
                    fill(line(bounds.size.width * part), rgb(ACCENT)).corner_radii(px(2.)),
                );
                let knob = Bounds::centered_at(
                    point(bounds.origin.x + bounds.size.width * part, middle),
                    size(px(14.), px(14.)),
                );
                window.paint_quad(fill(knob, white()).corner_radii(px(7.)));
            },
        )
        .size_full();
        let track = div().h(px(18.)).mx(px(7.)).child(track).when(on, |d| {
            d.cursor_pointer().on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    this.drag = Some(Drag::Slider(slider));
                    this.dragged(event.position, true, cx);
                }),
            )
        });
        div()
            .flex()
            .flex_col()
            .gap_0p5()
            .when(!on, |d| d.opacity(0.5))
            .child(
                row()
                    .justify_between()
                    .child(title)
                    .child(div().text_color(rgb(DIM)).child(slider.text(value))),
            )
            .child(track)
    }
}
