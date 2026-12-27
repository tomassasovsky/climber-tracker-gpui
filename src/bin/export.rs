//! export <clip> <saved work.plist> <start> <end> <out.mov or .mp4> [lut] [lens=x] [hd] [fps=24] [slow=12-14] [skeleton] [encoder=name]

use climber_tracker::{
    analysis::Control,
    framing::Quality,
    lut::Lut,
    project::{Codec, Project},
    render::{Request, export},
    timing::{Rate, Slow},
};
use std::{path::Path, time::Instant};

fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    anyhow::ensure!(
        a.len() >= 5,
        "usage: export <clip> <saved work.plist> <start> <end> <out.mov> [options]"
    );
    let has = |name: &str| a[5..].iter().any(|o| o == name);
    let value = |name: &str| a[5..].iter().find_map(|o| o.strip_prefix(name));
    let mut saved: Project = plist::from_file(&a[1])?;
    saved.framing.lens = value("lens=").map_or(Ok(0.), str::parse)?;
    let slow = value("slow=")
        .and_then(|s| s.split_once('-'))
        .map(|(a, b)| Ok::<_, std::num::ParseFloatError>(Slow::new(a.parse()?, b.parse()?)))
        .transpose()?;
    let request = Request {
        clip: a[0].clone().into(),
        output: a[4].clone().into(),
        start: a[2].parse()?,
        end: a[3].parse()?,
        samples: saved.samples,
        framing: saved.framing,
        quality: if has("hd") {
            Quality::Hd
        } else {
            Quality::Native
        },
        codec: if a[4].ends_with(".mp4") {
            Codec::H264
        } else {
            Codec::Hevc
        },
        rate: match value("fps=") {
            Some("24") => Rate::Fps24,
            Some("30") => Rate::Fps30,
            _ => Rate::Source,
        },
        slow: slow.into_iter().collect(),
        slowdown: saved.slowdown,
        skeleton: has("skeleton"),
        lut: match (saved.lut_path, has("lut")) {
            (Some(file), true) => Some(Lut::open(Path::new(&file))?.into()),
            _ => None,
        },
        lut_intensity: 1.,
        encoder: value("encoder=").map(Into::into),
    };
    let began = Instant::now();
    let r = export(&request, &Control::default())?;
    println!(
        "export: {:.2} s for {:.0} s, {}x{}, {} frames, {}, drawing {:.1} ms a frame",
        began.elapsed().as_secs_f64(),
        request.end - request.start,
        r.width,
        r.height,
        r.frames,
        r.encoder,
        r.render_ms
    );
    Ok(())
}
