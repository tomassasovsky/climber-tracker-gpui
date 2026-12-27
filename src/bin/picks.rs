//! For every climb in saved detections: selects the climber near its start, middle and end, follows them with the
//! second look, and compares the track with the climb.
//! picks <model.onnx> <detections.plist to find climbs in> <detections.plist to follow in> <clip> <engines>

use climber_tracker::{
    analysis::{Control, Finder},
    detect::{Engine, Frame},
    identity::{self, Pin, Settings},
    source::Source,
};
use std::{path::Path, time::Instant};

fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    anyhow::ensure!(
        a.len() >= 5,
        "usage: picks <model.onnx> <climbs from.plist> <follow in.plist> <clip> <engines>"
    );
    let engines: Vec<_> = a[4]
        .split(',')
        .map(|n| match n {
            "neural" => Engine::CoreMlNeural,
            "gpu" => Engine::CoreMlGpu,
            _ => Engine::Cpu,
        })
        .collect();
    let mut finder = Finder::new(
        Path::new(&a[0]),
        &std::env::temp_dir().join("climber-gpui-model"),
        &engines,
        4,
        3,
    )?;
    let (from, frames): (Vec<Frame>, Vec<Frame>) =
        (plist::from_file(&a[1])?, plist::from_file(&a[2])?);
    let clip = Path::new(&a[3]);
    let info = Source::open(clip, false, true)?.info;
    for climb in identity::climbs(
        &from,
        info.width as f64 / info.height as f64,
        &Settings::default(),
    ) {
        let inside = |t: f64| t >= climb.start && t <= climb.end;
        let seen: Vec<_> = climb.samples.iter().filter(|s| inside(s.time)).collect();
        for share in [0.1, 0.5, 0.9] {
            let pick = seen[((seen.len() - 1) as f64 * share) as usize];
            let began = Instant::now();
            let pin = Pin {
                time: pick.time,
                rect: pick.rect.unwrap(),
            };
            let result = finder.follow(
                clip,
                &info,
                frames.clone(),
                &[pin],
                &Settings::default(),
                &Control::default(),
            );
            let (mut same, mut other, mut lost) = (0, vec![], 0);
            for s in &seen {
                let track = result
                    .samples
                    .iter()
                    .min_by(|x, y| (x.time - s.time).abs().total_cmp(&(y.time - s.time).abs()))
                    .unwrap();
                let Some(b) = track.rect else {
                    lost += 1;
                    continue;
                };
                let c = s.rect.unwrap();
                let side = |i: usize| {
                    ((b[0][i] + b[1][i]).min(c[0][i] + c[1][i]) - b[0][i].max(c[0][i])).max(0.)
                };
                if side(0) * side(1) > 0.4 * (b[1][0] * b[1][1]).min(c[1][0] * c[1][1]) {
                    same += 1
                } else {
                    other.push(s.time as i32)
                }
            }
            let track: Vec<_> = result.samples.iter().filter(|s| inside(s.time)).collect();
            let covered = track.iter().filter(|s| s.rect.is_some()).count();
            let added: usize = result.frames.iter().map(|f| f.people.len()).sum::<usize>()
                - frames.iter().map(|f| f.people.len()).sum::<usize>();
            println!(
                "{:4.0}-{:<4.0} picked at {:4.0}: same {same}, other {}, lost {lost}, climber seen in {}% of the climb, second look added {added} in {:.1} s {:?}{}",
                climb.start,
                climb.end,
                pick.time,
                other.len(),
                100 * covered / track.len().max(1),
                began.elapsed().as_secs_f32(),
                &other[..other.len().min(8)],
                result
                    .problem
                    .map_or(String::new(), |p| format!(" PROBLEM {p}"))
            );
        }
    }
    Ok(())
}
