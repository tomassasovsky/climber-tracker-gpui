use climber_tracker::{detect::Frame, framing::Sample, identity::*};
fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let f: Vec<Frame> = plist::from_file(&a[0]).unwrap();
    let (lo, hi): (f64, f64) = (a[1].parse().unwrap(), a[2].parse().unwrap());
    let show = |name: &str, v: &[Sample]| {
        println!(
            "{name}: {}",
            v.iter()
                .filter(|s| s.time >= lo && s.time <= hi)
                .map(|s| match s.rect {
                    Some(r) => format!(
                        "{:.0}:x{:.2}y{:.2}h{:.2}",
                        s.time,
                        r[0][0] + r[1][0] / 2.,
                        r[0][1],
                        r[1][1]
                    ),
                    None => format!("{:.0}:-", s.time),
                })
                .collect::<Vec<_>>()
                .join(" ")
        )
    };
    for c in climbs(&f, 0.75, &Settings::default()) {
        if c.end < lo || c.start > hi {
            continue;
        }
        show(&format!("climb {:.0}-{:.0}", c.start, c.end), &c.samples);
        let seen: Vec<_> = c
            .samples
            .iter()
            .filter(|s| s.rect.is_some() && s.time >= c.start && s.time <= c.end)
            .collect();
        let p = seen[seen.len() / 10];
        show(
            &format!("   followed from {:.0}", p.time),
            &solve(
                &f,
                &[Pin {
                    time: p.time,
                    rect: p.rect.unwrap(),
                }],
                0.75,
                &Settings::default(),
            ),
        );
    }
}
