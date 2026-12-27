//! Finds people in a clip and saves them.
//! detect <model.onnx> <clip> <out.plist> <readers> <engines, such as neural,gpu or cpu,cpu> [threads per cpu engine] [precise]

use climber_tracker::{
    analysis::{Control, Detail, Finder},
    detect::Engine,
    source::Source,
};
use std::{path::Path, time::Instant};

fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    anyhow::ensure!(
        a.len() >= 5,
        "usage: detect <model.onnx> <clip> <out.plist> <readers> <engines> [threads] [precise]"
    );
    let threads = a.get(5).map_or(Ok(1), |t| t.parse())?;
    let detail = if a.get(6).is_some_and(|d| d == "precise") {
        Detail::Precise
    } else {
        Detail::Fast
    };
    let engines = a[4]
        .split(',')
        .map(|name| {
            Ok(match name {
                "neural" => Engine::CoreMlNeural,
                "gpu" => Engine::CoreMlGpu,
                "cpu" => Engine::Cpu,
                _ => anyhow::bail!("unknown engine {name}"),
            })
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    let began = Instant::now();
    let mut finder = Finder::new(
        Path::new(&a[0]),
        &std::env::temp_dir().join("climber-gpui-model"),
        &engines,
        threads,
        a[3].parse()?,
    )?;
    let ready = began.elapsed().as_secs_f32();
    let began = Instant::now();
    let clip = Path::new(&a[1]);
    let frames = finder.first_pass(
        clip,
        0.,
        Source::open(clip, false, true)?.info.duration,
        detail,
        &Control::default(),
    )?;
    println!(
        "{}: {} frames in {:.2} s (model ready after {ready:.1} s)",
        a[4],
        frames.len(),
        began.elapsed().as_secs_f32()
    );
    plist::to_file_binary(&a[2], &frames)?;
    Ok(())
}
