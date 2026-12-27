//! The frame of the clip with what is drawn over it: the crop, the boxes, the skeleton and the grid.

use super::controls::*;
use crate::{
    painter::Image,
    studio::{Box2, Drag, Mode, Studio},
};
use climber_tracker::{
    framing::{Lens, Rect},
    skeleton::Skeleton,
};
use gpui::{
    AnyElement, BorderStyle, Bounds, ContentMask, Context, Corners, Hsla, MouseButton,
    MouseDownEvent, PathBuilder, Pixels, Point, Rgba, Window, black, canvas, div, fill, outline,
    point, prelude::*, px, rgb, rgba, size,
};
use std::sync::atomic::Ordering::Relaxed;

const GRID_CELLS: usize = 12;

/// What is drawn over the cropped picture.
struct CroppedOverlay {
    skeleton: Option<Skeleton>,
    grid: bool,
    time: f64,
    crop: Rect,
    /// The size of the whole picture of the clip.
    filmed: (f64, f64),
    lens: Option<Lens>,
}

/// What is drawn over the whole picture.
struct SourceOverlay {
    /// The edge of the crop, in pixels of the clip.
    crop_edge: Vec<(f64, f64)>,
    filmed: (f64, f64),
    tracked: Option<Box2>,
    selected: Option<Box2>,
    /// The box the mouse is drawing now, on screen.
    dragged: Option<Bounds<Pixels>>,
}

enum Overlay {
    Cropped(CroppedOverlay),
    Source(SourceOverlay),
}

impl CroppedOverlay {
    fn paint(&self, area: Bounds<Pixels>, window: &mut Window) {
        self.paint_skeleton(area, window);
        if self.grid {
            paint_grid(area, window)
        }
    }

    fn paint_skeleton(&self, area: Bounds<Pixels>, window: &mut Window) {
        let Some(skeleton) = &self.skeleton else {
            return;
        };
        let shown = (
            f32::from(area.size.width) as f64,
            f32::from(area.size.height) as f64,
        );
        for mark in skeleton.marks(self.time, self.crop, self.filmed, shown, self.lens) {
            let place = |(x, y): (f32, f32)| area.origin + point(px(x), px(y));
            let [r, g, b] = mark.colour;
            let colour = Rgba {
                r,
                g,
                b,
                a: mark.alpha,
            };
            if mark.from == mark.to {
                let diameter = px(mark.radius * 2.);
                let dot = Bounds::centered_at(place(mark.from), size(diameter, diameter));
                window.paint_quad(fill(dot, colour).corner_radii(px(mark.radius)));
            } else {
                let mut bone = PathBuilder::stroke(px(mark.radius * 2.));
                bone.move_to(place(mark.from));
                bone.line_to(place(mark.to));
                paint_path(bone, colour, window);
            }
        }
    }
}

impl SourceOverlay {
    fn paint(&self, area: Bounds<Pixels>, window: &mut Window) {
        let (width, height) = self.filmed;
        let edge: Vec<_> = self
            .crop_edge
            .iter()
            .map(|(x, y)| place_in(area, x / width, y / height))
            .collect();
        let corners = [
            area.origin,
            area.top_right(),
            area.bottom_right(),
            area.bottom_left(),
        ];
        let mut outside = PathBuilder::fill();
        add_polygon(&mut outside, &corners);
        add_polygon(&mut outside, &edge);
        paint_path(outside, rgba(0x0000008c), window);
        let mut frame = PathBuilder::stroke(px(1.5));
        add_polygon(&mut frame, &edge);
        paint_path(frame, rgba(0xffffffe6), window);

        let on_screen = |[[x, y], [w, h]]: Box2| {
            Bounds::from_corners(place_in(area, x, y + h), place_in(area, x + w, y))
        };
        if let Some(tracked) = self.tracked {
            window.paint_quad(
                outline(on_screen(tracked), rgb(GREEN), BorderStyle::Solid)
                    .border_widths(px(2.))
                    .corner_radii(px(3.)),
            )
        }
        if let Some(selected) = self.selected {
            window.paint_quad(
                outline(on_screen(selected), rgb(YELLOW), BorderStyle::Dashed)
                    .border_widths(px(2.5))
                    .corner_radii(px(3.)),
            )
        }
        if let Some(dragged) = self.dragged {
            window.paint_quad(
                outline(dragged, rgb(YELLOW), BorderStyle::Dashed).border_widths(px(1.5)),
            )
        }
    }
}

/// The place on screen of a point given as fractions of the picture, with y going up.
fn place_in(area: Bounds<Pixels>, x: f64, y: f64) -> Point<Pixels> {
    area.origin
        + point(
            area.size.width * x as f32,
            area.size.height * (1. - y) as f32,
        )
}

fn add_polygon(path: &mut PathBuilder, points: &[Point<Pixels>]) {
    let Some((first, rest)) = points.split_first() else {
        return;
    };
    path.move_to(*first);
    for point in rest {
        path.line_to(*point)
    }
    path.close();
}

fn paint_path(path: PathBuilder, colour: impl Into<Hsla>, window: &mut Window) {
    match path.build() {
        Ok(path) => window.paint_path(path, colour.into()),
        Err(error) => log::error!("could not draw a shape: {error}"),
    }
}

fn paint_grid(area: Bounds<Pixels>, window: &mut Window) {
    for i in 1..GRID_CELLS {
        let part = i as f32 / GRID_CELLS as f32;
        let (x, y) = (
            area.origin.x + area.size.width * part,
            area.origin.y + area.size.height * part,
        );
        // A dark line under a bright one shows on any picture.
        for (thickness, colour) in [(px(2.), rgba(0x00000066)), (px(1.), rgba(0xffffffb3))] {
            let upright = Bounds {
                origin: point(x - thickness / 2., area.origin.y),
                size: size(thickness, area.size.height),
            };
            let level = Bounds {
                origin: point(area.origin.x, y - thickness / 2.),
                size: size(area.size.width, thickness),
            };
            window.paint_quad(fill(upright, colour));
            window.paint_quad(fill(level, colour));
        }
    }
}

impl Studio {
    fn overlay(&self, time: f64, filmed: (f64, f64)) -> Overlay {
        let whole = Rect {
            x: 0.,
            y: 0.,
            w: filmed.0,
            h: filmed.1,
        };
        let crop = self.path.as_ref().map_or(whole, |path| path.at(time));
        let lens = self.path.as_ref().and_then(|path| path.lens);
        if self.mode == Mode::Cropped {
            return Overlay::Cropped(CroppedOverlay {
                skeleton: self.skeleton.clone(),
                grid: self.grid,
                time,
                crop,
                filmed,
                lens,
            });
        }
        let crop_edge = match lens {
            Some(lens) => lens.outline(crop),
            None => vec![
                (crop.x, crop.y),
                (crop.x + crop.w, crop.y),
                (crop.x + crop.w, crop.y + crop.h),
                (crop.x, crop.y + crop.h),
            ],
        };
        let dragged = match self.drag {
            Some(Drag::Box { from, to }) => Some(Bounds::from_corners(
                point(from.x.min(to.x), from.y.min(to.y)),
                point(from.x.max(to.x), from.y.max(to.y)),
            )),
            _ => None,
        };
        Overlay::Source(SourceOverlay {
            crop_edge,
            filmed,
            tracked: self.current_box(),
            selected: self.selection,
            dragged,
        })
    }

    fn empty_picture(&self, cx: &mut Context<Self>) -> AnyElement {
        let shortcut = if cfg!(target_os = "macos") {
            "⌘O"
        } else {
            "Ctrl+O"
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_3()
            .text_color(rgb(DIM))
            .bg(black())
            .child(
                div()
                    .text_xl()
                    .child(format!("Drop a video here, or press {shortcut}")),
            )
            .child(button(cx, "open-middle", "Open…", true, |this, _, cx| {
                this.ask_for_video(cx)
            }))
            .into_any_element()
    }

    pub(super) fn picture(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(clip) = &self.clip else {
            return self.empty_picture(cx);
        };
        let info = &clip.player.info;
        let filmed = (info.width as f64, info.height as f64);
        let ratio = match self.mode {
            Mode::Cropped => self.project.framing.aspect.ratio(),
            Mode::Source => filmed.0 / filmed.1,
        } as f32;
        let image = clip.player.image();
        let overlay = self.overlay(clip.player.time(), filmed);
        let (picture_area, space) = (self.picture_area.clone(), self.space.clone());
        let picture = canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                window.paint_quad(fill(bounds, black()));
                let width = bounds.size.width.min(bounds.size.height * ratio);
                let area = Bounds::centered_at(bounds.center(), size(width, width / ratio));
                picture_area.set(area);
                let pixels = |length: Pixels| (f32::from(length) * window.scale_factor()) as u64;
                space.store(
                    pixels(bounds.size.width) << 32 | pixels(bounds.size.height),
                    Relaxed,
                );
                let Some(image) = image else { return };
                match image {
                    Image::Bitmap(image) => {
                        let corners = Corners::default();
                        if let Err(error) = window.paint_image(area, area, corners, image, 0, false)
                        {
                            log::error!("could not draw the picture: {error}")
                        }
                    }
                    #[cfg(target_os = "macos")]
                    Image::Surface(surface) => window.paint_surface(area, surface.0),
                }
                window.with_content_mask(
                    Some(ContentMask { bounds: area }),
                    |window| match &overlay {
                        Overlay::Cropped(overlay) => overlay.paint(area, window),
                        Overlay::Source(overlay) => overlay.paint(area, window),
                    },
                );
            },
        );
        div()
            .size_full()
            .child(picture.size_full())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    let inside = this.picture_area.get().contains(&event.position);
                    if this.mode == Mode::Source && !this.is_busy() && inside {
                        this.drag = Some(Drag::Box {
                            from: event.position,
                            to: event.position,
                        });
                        cx.notify();
                    }
                }),
            )
            .into_any_element()
    }
}
