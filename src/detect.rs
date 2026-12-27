//! Finds people in one picture with the YOLO pose model, through ONNX Runtime.

use crate::convert::{Bgra, Region, convert};
use ffmpeg_next::frame::Video;
#[cfg(target_os = "macos")]
use ort::ep;
use ort::{
    environment::Environment,
    session::{Session, builder::SessionBuilder},
    value::TensorRef,
};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::path::Path;

pub const WIDTH: usize = 960;
pub const HEIGHT: usize = 1280;

/// Fractions of the upright picture, with y going up from the bottom.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Person {
    #[serde(rename = "box")]
    pub rect: [[f64; 2]; 2],
    pub score: f32,
    pub keypoints: Vec<[f32; 3]>,
    /// Colours of the torso, for telling people apart.
    #[serde(default)]
    pub signature: Vec<f32>,
    /// Found by the zoomed second look, not by the first pass over the whole frame.
    #[serde(
        default,
        rename = "secondLook",
        skip_serializing_if = "Option::is_none"
    )]
    pub second_look: Option<bool>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Frame {
    pub time: f64,
    pub people: Vec<Person>,
}

/// The model's input picture, and how the video frame was placed in it.
pub struct Input {
    pub time: f64,
    picture: Bgra,
    scale: f64,
    pad: (f64, f64),
    size: (f64, f64),
}

impl Input {
    pub fn new(
        frame: &Video,
        time: f64,
        turns: u8,
        width: usize,
        height: usize,
    ) -> anyhow::Result<Self> {
        let scale = (WIDTH as f64 / width as f64).min(HEIGHT as f64 / height as f64);
        let pad = (
            (WIDTH as f64 - width as f64 * scale) / 2.,
            (HEIGHT as f64 - height as f64 * scale) / 2.,
        );
        // Whole-number shrinking averages every pixel; what is left is interpolated.
        let step = ((1. / scale + 1e-6) as usize).max(1);
        let mut small = convert(
            frame,
            turns,
            Region {
                x: 0,
                y: 0,
                w: width / step * step,
                h: height / step * step,
            },
            step,
        )?;
        // The model gets screen colours (sRGB), which are a little brighter than video colours.
        let curve = screen_curve();
        small.data.iter_mut().for_each(|v| *v = curve[*v as usize]);
        let picture = if (small.width, small.height) == (WIDTH, HEIGHT) {
            small
        } else {
            letterbox(&small, scale * step as f64, pad)
        };
        Ok(Self {
            time,
            picture,
            scale,
            pad,
            size: (width as f64, height as f64),
        })
    }
}

impl Input {
    /// Fills the model's input from a square of the given side: `at` gives the colours (blue, green, red) at a place
    /// in the square, in pixels from its bottom left, or nothing outside the picture.
    pub fn square(time: f64, side: f64, at: impl Fn(f64, f64) -> Option<[f32; 3]> + Sync) -> Self {
        let scale = (WIDTH as f64 / side).min(HEIGHT as f64 / side);
        let pad = (
            (WIDTH as f64 - side * scale) / 2.,
            (HEIGHT as f64 - side * scale) / 2.,
        );
        // Shrinking takes the average of several places per pixel.
        let n = (1. / scale).ceil().max(1.) as usize;
        let curve = screen_curve();
        let mut data = vec![114u8; WIDTH * HEIGHT * 4];
        data.par_chunks_mut(WIDTH * 4)
            .enumerate()
            .for_each(|(row, line)| {
                let y =
                    |i: usize| side - (row as f64 + (i as f64 + 0.5) / n as f64 - pad.1) / scale;
                if y(0) > side || y(n - 1) < 0. {
                    return;
                }
                for (column, pixel) in line.chunks_exact_mut(4).enumerate() {
                    let x =
                        |i: usize| (column as f64 + (i as f64 + 0.5) / n as f64 - pad.0) / scale;
                    if x(0) < 0. || x(n - 1) > side {
                        continue;
                    }
                    let mut sum = [0f32; 3];
                    let mut count = 0.;
                    for i in 0..n * n {
                        let Some(c) = at(x(i % n), y(i / n)) else {
                            continue;
                        };
                        for k in 0..3 {
                            sum[k] += c[k]
                        }
                        count += 1.;
                    }
                    if count == 0. {
                        continue;
                    }
                    for k in 0..3 {
                        pixel[k] = curve[(sum[k] / count).round() as usize]
                    }
                }
            });
        Self {
            time,
            picture: Bgra {
                width: WIDTH,
                height: HEIGHT,
                data,
            },
            scale,
            pad,
            size: (side, side),
        }
    }
}

/// From video brightness (gamma 1.961, as Apple reads BT.709) to sRGB.
fn screen_curve() -> [u8; 256] {
    std::array::from_fn(|i| {
        let light = (i as f64 / 255.).powf(1.961);
        let v = if light <= 0.0031308 {
            light * 12.92
        } else {
            1.055 * light.powf(1. / 2.4) - 0.055
        };
        (v * 255.).round() as u8
    })
}

fn letterbox(from: &Bgra, scale: f64, pad: (f64, f64)) -> Bgra {
    let mut data = vec![114u8; WIDTH * HEIGHT * 4];
    for y in 0..HEIGHT {
        let sy = (y as f64 + 0.5 - pad.1) / scale - 0.5;
        if sy < -0.5 || sy > from.height as f64 - 0.5 {
            continue;
        }
        for x in 0..WIDTH {
            let sx = (x as f64 + 0.5 - pad.0) / scale - 0.5;
            if sx < -0.5 || sx > from.width as f64 - 0.5 {
                continue;
            }
            let (x0, y0) = (sx.max(0.) as usize, sy.max(0.) as usize);
            let (x1, y1) = ((x0 + 1).min(from.width - 1), (y0 + 1).min(from.height - 1));
            let (fx, fy) = (sx.max(0.) - x0 as f64, sy.max(0.) - y0 as f64);
            for c in 0..3 {
                let p = |x: usize, y: usize| from.data[(y * from.width + x) * 4 + c] as f64;
                let v = (p(x0, y0) * (1. - fx) + p(x1, y0) * fx) * (1. - fy)
                    + (p(x0, y1) * (1. - fx) + p(x1, y1) * fx) * fy;
                data[(y * WIDTH + x) * 4 + c] = v.round() as u8;
            }
        }
    }
    Bgra {
        width: WIDTH,
        height: HEIGHT,
        data,
    }
}

/// What runs the model.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Engine {
    Cpu,
    CoreMlNeural,
    CoreMlGpu,
}

pub struct Detector {
    session: Session,
    values: Vec<f32>,
    pub min_score: f32,
}

/// Runs the model with Core ML, on the graphics chip or the neural engine.
#[cfg(target_os = "macos")]
fn with_core_ml(
    builder: SessionBuilder,
    engine: Engine,
    cache: &Path,
) -> anyhow::Result<SessionBuilder> {
    let units = if engine == Engine::CoreMlNeural {
        ep::coreml::ComputeUnits::CPUAndNeuralEngine
    } else {
        ep::coreml::ComputeUnits::CPUAndGPU
    };
    let provider = ep::CoreML::default()
        .with_model_format(ep::coreml::ModelFormat::MLProgram)
        .with_static_input_shapes(true)
        .with_compute_units(units)
        .with_model_cache_dir(cache.join(format!("{engine:?}")).display())
        .build()
        .error_on_failure();
    builder
        .with_execution_providers([provider])
        .map_err(|e| anyhow::anyhow!("{e}"))
}
#[cfg(not(target_os = "macos"))]
fn with_core_ml(_: SessionBuilder, _: Engine, _: &Path) -> anyhow::Result<SessionBuilder> {
    anyhow::bail!("Core ML only exists on Macs")
}

impl Detector {
    /// `cache`: where Core ML keeps its converted copy of the model, so that later starts are quick.
    pub fn new(
        runtime: &Environment,
        model: &Path,
        engine: Engine,
        threads: usize,
        cache: &Path,
    ) -> anyhow::Result<Self> {
        let wrong = |e: &dyn std::fmt::Display| anyhow::anyhow!("{e}");
        let mut builder = Session::builder(runtime)?
            .with_intra_threads(threads)
            .map_err(|e| wrong(&e))?;
        if engine != Engine::Cpu {
            builder = with_core_ml(builder, engine, cache)?
        }
        let session = builder.commit_from_file(model)?;
        Ok(Self {
            session,
            values: vec![0.; 3 * WIDTH * HEIGHT],
            min_score: 0.25,
        })
    }

    pub fn detect(&mut self, input: &Input) -> anyhow::Result<Frame> {
        let (red, rest) = self.values.split_at_mut(WIDTH * HEIGHT);
        let (green, blue) = rest.split_at_mut(WIDTH * HEIGHT);
        for (i, p) in input.picture.data.chunks_exact(4).enumerate() {
            blue[i] = p[0] as f32 / 255.;
            green[i] = p[1] as f32 / 255.;
            red[i] = p[2] as f32 / 255.;
        }
        let tensor = TensorRef::from_array_view(([1usize, 3, HEIGHT, WIDTH], &*self.values))?;
        let outputs = self.session.run(ort::inputs![tensor])?;
        let (shape, values) = outputs[0].try_extract_tensor::<f32>()?;
        anyhow::ensure!(
            shape.len() == 3 && shape[1] == 56,
            "unexpected model output {shape:?}"
        );
        let mut people = read(values, shape[2] as usize, self.min_score, input);
        for person in &mut people {
            person.signature = signature(person, input)
        }
        Ok(Frame {
            time: input.time,
            people,
        })
    }
}

/// The model gives 56 rows: box centre and size, score, then x, y and confidence of 17 joints.
fn read(values: &[f32], n: usize, min_score: f32, input: &Input) -> Vec<Person> {
    let v = |row: usize, i: usize| values[row * n + i] as f64;
    let x = |x: f64| (x - input.pad.0) / input.scale / input.size.0;
    let y = |y: f64| 1. - (y - input.pad.1) / input.scale / input.size.1;
    let mut found: Vec<Person> = (0..n)
        .filter(|&i| values[4 * n + i] >= min_score)
        .map(|i| {
            let (cx, cy, w, h) = (v(0, i), v(1, i), v(2, i), v(3, i));
            Person {
                rect: [
                    [x(cx - w / 2.), y(cy + h / 2.)],
                    [
                        w / input.scale / input.size.0,
                        h / input.scale / input.size.1,
                    ],
                ],
                score: v(4, i) as f32,
                keypoints: (0..17)
                    .map(|k| {
                        [
                            x(v(5 + k * 3, i)) as f32,
                            y(v(6 + k * 3, i)) as f32,
                            v(7 + k * 3, i) as f32,
                        ]
                    })
                    .collect(),
                signature: vec![],
                second_look: None,
            }
        })
        .collect();
    found.sort_by(|a, b| b.score.total_cmp(&a.score));
    let mut kept: Vec<Person> = vec![];
    for person in found {
        if kept.len() < 30 && kept.iter().all(|k| overlap(&k.rect, &person.rect) < 0.5) {
            kept.push(person)
        }
    }
    kept
}

/// Shared area divided by total area.
pub fn overlap(a: &[[f64; 2]; 2], b: &[[f64; 2]; 2]) -> f64 {
    let side =
        |i: usize| ((a[0][i] + a[1][i]).min(b[0][i] + b[1][i]) - a[0][i].max(b[0][i])).max(0.);
    let shared = side(0) * side(1);
    shared / (a[1][0] * a[1][1] + b[1][0] * b[1][1] - shared)
}

/// 12 hues plus 4 brightness steps for colourless pixels, over a 12x12 grid on the torso.
fn signature(person: &Person, input: &Input) -> Vec<f32> {
    let joints: Vec<_> = [5, 6, 11, 12]
        .iter()
        .map(|&i| person.keypoints[i])
        .filter(|k| k[2] > 0.5)
        .collect();
    let [[bx, by], [bw, bh]] = person.rect;
    let (x0, y0, x1, y1) = if joints.len() >= 3 {
        let span = |i: usize| {
            joints.iter().fold((f64::MAX, f64::MIN), |r, k| {
                (r.0.min(k[i] as f64), r.1.max(k[i] as f64))
            })
        };
        let ((l, r), (b, t)) = (span(0), span(1));
        (l - (r - l) * 0.1, b, r + (r - l) * 0.1, t)
    } else {
        (bx + bw * 0.25, by + bh * 0.4, bx + bw * 0.75, by + bh * 0.8)
    };
    let px = |x: f64| x * input.size.0 * input.scale + input.pad.0;
    let py = |y: f64| (1. - y) * input.size.1 * input.scale + input.pad.1;
    let (x0, x1, y0, y1) = (px(x0), px(x1), py(y1), py(y0));
    let (mut bins, mut count) = (vec![0f32; 16], 0f32);
    for i in 0..144 {
        let x = x0 + (x1 - x0) * ((i % 12) as f64 + 0.5) / 12.;
        let y = y0 + (y1 - y0) * ((i / 12) as f64 + 0.5) / 12.;
        if x < 0. || y < 0. || x >= WIDTH as f64 || y >= HEIGHT as f64 {
            continue;
        }
        let p = &input.picture.data[(y as usize * WIDTH + x as usize) * 4..];
        let (b, g, r) = (p[0] as f32 / 255., p[1] as f32 / 255., p[2] as f32 / 255.);
        let (most, least) = (r.max(g).max(b), r.min(g).min(b));
        let d = most - least;
        if most < 0.15 || d / most < 0.2 {
            bins[12 + ((most * 4.) as usize).min(3)] += 1.;
        } else {
            let h = if most == r {
                (g - b) / d
            } else if most == g {
                2. + (b - r) / d
            } else {
                4. + (r - g) / d
            };
            bins[((if h < 0. { h + 6. } else { h } / 6. * 12.) as usize).min(11)] += 1.;
        }
        count += 1.;
    }
    if count > 0. {
        bins.iter_mut().for_each(|b| *b /= count)
    }
    bins
}
