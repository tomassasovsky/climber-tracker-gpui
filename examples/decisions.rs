//! Writes every decision of the tracker as text, to compare with the Swift version.
use climber_tracker::{detect::Frame, identity::*};
use std::fmt::Write;
#[derive(serde::Deserialize)]
struct Saved {
    frames: Vec<Frame>,
}
fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let frames: Vec<Frame> = plist::from_file(&a[0])
        .or_else(|_| plist::from_file::<_, Saved>(&a[0]).map(|s| s.frames))?;
    let r = |b: Option<[[f64; 2]; 2]>| {
        b.map_or("-".into(), |b| {
            format!(
                "{:.5} {:.5} {:.5} {:.5}",
                b[0][0], b[0][1], b[1][0], b[1][1]
            )
        })
    };
    let mut lines: Vec<String> = assignments(&frames, 0.75, &Settings::default())
        .iter()
        .map(|a| {
            format!(
                "A {:.3} t{} p{} {}",
                a.time,
                a.track,
                a.identity,
                r(Some(a.person.rect))
            )
        })
        .collect();
    lines.sort();
    let climbs = climbs(&frames, 0.75, &Settings::default());
    for c in &climbs {
        lines.push(format!("C {:.3} {:.3} {}", c.start, c.end, c.samples.len()));
        lines.extend(
            c.samples
                .iter()
                .map(|s| format!("c {:.3} {}", s.time, r(s.rect))),
        );
    }
    let mut solve_for = |name: String, pins: &[Pin], follow_next: bool| {
        lines.push(format!("S {name}"));
        for s in solve(
            &frames,
            pins,
            0.75,
            &Settings {
                follow_next,
                ..Default::default()
            },
        ) {
            let mut l = format!("s {:.3} {}", s.time, r(s.rect));
            if let Some(a) = s.anchor {
                write!(l, " a {:.5} {:.5}", a[0], a[1]).unwrap()
            }
            lines.push(l);
        }
    };
    let pins: Vec<Pin> = climbs
        .iter()
        .map(|c| {
            let s = &c.samples[c.samples.len() / 2];
            Pin {
                time: s.time,
                rect: s.rect.unwrap(),
            }
        })
        .collect();
    for (i, p) in pins.iter().enumerate() {
        solve_for(format!("one {i}"), std::slice::from_ref(p), false);
        solve_for(format!("next {i}"), std::slice::from_ref(p), true);
    }
    for i in 1..pins.len() {
        solve_for(format!("two {i}"), &pins[i - 1..=i], false)
    }
    solve_for(
        "nobody there".into(),
        &[Pin {
            time: frames[frames.len() / 2].time,
            rect: [[0.45, 0.9], [0.05, 0.08]],
        }],
        false,
    );
    std::fs::write(&a[1], lines.join("\n"))?;
    Ok(())
}
