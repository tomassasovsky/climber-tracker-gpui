//! Turns a decoded 4:2:0 frame into the upright BGRA picture that GPUI draws.
//!
//! Shrinking, colour conversion and rotation happen in one pass, in plain Rust, so it is the same on every platform.

use ffmpeg_next::{format::Pixel, frame::Video};
use rayon::prelude::*;

/// Part of the upright picture, in its pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Region {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

pub struct Bgra {
    pub width: usize,
    pub height: usize,
    pub data: Vec<u8>,
}

/// `turns`: clockwise quarter turns that make the frame upright. Each `step`×`step` block becomes one pixel.
pub fn convert(frame: &Video, turns: u8, region: Region, step: usize) -> anyhow::Result<Bgra> {
    let p = |i: usize| (frame.data(i), frame.stride(i));
    let (y, ys) = p(0);
    // Samples are brought to 10 bits.
    let wide = |d: &[u8], at: usize| u16::from_le_bytes([d[at], d[at + 1]]) as i32;
    let out = match frame.format() {
        Pixel::P010LE => {
            let (c, cs) = p(1);
            run(
                frame,
                turns,
                region,
                step,
                |x, r| wide(y, r * ys + x * 2) >> 6,
                |x, r| {
                    let at = r * cs + x * 4;
                    (wide(c, at) >> 6, wide(c, at + 2) >> 6)
                },
            )
        }
        Pixel::NV12 => {
            let (c, cs) = p(1);
            run(
                frame,
                turns,
                region,
                step,
                |x, r| (y[r * ys + x] as i32) << 2,
                |x, r| {
                    let at = r * cs + x * 2;
                    ((c[at] as i32) << 2, (c[at + 1] as i32) << 2)
                },
            )
        }
        Pixel::YUV420P10LE => {
            let ((u, us), (v, vs)) = (p(1), p(2));
            run(
                frame,
                turns,
                region,
                step,
                |x, r| wide(y, r * ys + x * 2),
                |x, r| (wide(u, r * us + x * 2), wide(v, r * vs + x * 2)),
            )
        }
        Pixel::YUV420P | Pixel::YUVJ420P => {
            let ((u, us), (v, vs)) = (p(1), p(2));
            run(
                frame,
                turns,
                region,
                step,
                |x, r| (y[r * ys + x] as i32) << 2,
                |x, r| ((u[r * us + x] as i32) << 2, (v[r * vs + x] as i32) << 2),
            )
        }
        other => anyhow::bail!("unsupported pixel format {other:?}"),
    };
    Ok(out)
}

fn run(
    frame: &Video,
    turns: u8,
    region: Region,
    step: usize,
    luma: impl Fn(usize, usize) -> i32 + Sync,
    chroma: impl Fn(usize, usize) -> (i32, i32) + Sync,
) -> Bgra {
    const BAND: usize = 32;
    let (fw, fh) = (frame.width() as usize, frame.height() as usize);
    let (width, height) = (region.w / step, region.h / step);
    let mut data = vec![0u8; width * height * 4];
    let pixel = |ox: usize, oy: usize| -> [u8; 4] {
        let (dx, dy) = (region.x + ox * step, region.y + oy * step);
        // The stored block that becomes this upright pixel, from its top left.
        let (sx, sy) = match turns {
            0 => (dx, dy),
            1 => (dy, fh - step - dx),
            2 => (fw - step - dx, fh - step - dy),
            _ => (fw - step - dy, dx),
        };
        let y = if step == 1 {
            luma(sx, sy)
        } else {
            let mut sum = 0;
            for r in sy..sy + step {
                for x in sx..sx + step {
                    sum += luma(x, r)
                }
            }
            sum / (step * step) as i32
        };
        let (u, v) = chroma((sx + step / 2) / 2, (sy + step / 2) / 2);
        // BT.709, video range, 10 bits in, 8 bits out.
        let (y, u, v) = ((y - 64) * 19077, u - 512, v - 512);
        let to8 = |c: i32| ((c + (1 << 15)) >> 16).clamp(0, 255) as u8;
        [
            to8(y + 34610 * u),
            to8(y - 3494 * u - 8733 * v),
            to8(y + 29372 * v),
            255,
        ]
    };
    data.par_chunks_mut(width * 4 * BAND)
        .enumerate()
        .for_each(|(band, out)| {
            let rows = out.len() / (width * 4);
            // For sideways frames an upright column is a stored row, so walking columns first keeps reads in order.
            if turns % 2 == 1 {
                for ox in 0..width {
                    for row in 0..rows {
                        let at = (row * width + ox) * 4;
                        out[at..at + 4].copy_from_slice(&pixel(ox, band * BAND + row));
                    }
                }
            } else {
                for row in 0..rows {
                    for ox in 0..width {
                        let at = (row * width + ox) * 4;
                        out[at..at + 4].copy_from_slice(&pixel(ox, band * BAND + row));
                    }
                }
            }
        });
    Bgra {
        width,
        height,
        data,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 64x32 grey frame whose stored top left quarter is red.
    fn frame() -> Video {
        let mut f = Video::new(Pixel::YUV420P, 64, 32);
        for plane in 0..3 {
            let stride = f.stride(plane);
            let (w, h) = if plane == 0 { (64, 32) } else { (32, 16) };
            for y in 0..h {
                for x in 0..w {
                    let red = x < w / 2 && y < h / 2;
                    let value = [
                        if red { 63 } else { 126 },
                        if red { 102 } else { 128 },
                        if red { 240 } else { 128 },
                    ][plane];
                    f.data_mut(plane)[y * stride + x] = value;
                }
            }
        }
        f
    }

    #[test]
    fn red_corner_lands_in_the_right_place() {
        // Corners in the order top left, top right, bottom right, bottom left.
        for turns in 0..4u8 {
            for step in [1, 2, 4] {
                let (w, h) = if turns % 2 == 1 { (32, 64) } else { (64, 32) };
                let out = convert(&frame(), turns, Region { x: 0, y: 0, w, h }, step).unwrap();
                let (ow, oh) = (w / step, h / step);
                assert_eq!((out.width, out.height), (ow, oh));
                for (i, (x, y)) in [(0, 0), (ow - 1, 0), (ow - 1, oh - 1), (0, oh - 1)]
                    .into_iter()
                    .enumerate()
                {
                    let px = &out.data[(y * ow + x) * 4..][..4];
                    let red = px[2] > 240 && px[0] < 15 && px[1] < 15;
                    let grey = px[..3].iter().all(|c| (120..136).contains(c));
                    assert!(
                        if i == turns as usize { red } else { grey },
                        "turns {turns} step {step} corner {i}: {px:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_region_is_cut_out() {
        let out = convert(
            &frame(),
            0,
            Region {
                x: 30,
                y: 4,
                w: 4,
                h: 2,
            },
            1,
        )
        .unwrap();
        assert!(out.data[2] > 240 && out.data[1] < 15);
        assert!((120..136).contains(&out.data[3 * 4 + 1]));
    }
}
