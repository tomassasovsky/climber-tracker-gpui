use climber_tracker::{detect::Frame, identity::*};
#[derive(serde::Deserialize)]
struct Saved {
    frames: Vec<Frame>,
}
fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let frames: Vec<Frame> = plist::from_file(&a[0])
        .or_else(|_| plist::from_file::<_, Saved>(&a[0]).map(|s| s.frames))
        .unwrap();
    let (from, to): (f64, f64) = (a[1].parse().unwrap(), a[2].parse().unwrap());
    let mut t = std::collections::BTreeMap::<usize, Vec<Assignment>>::new();
    for x in assignments(&frames, 0.75, &Settings::default()) {
        t.entry(x.track).or_default().push(x)
    }
    let mut v: Vec<_> = t
        .into_values()
        .filter(|v| v[0].time < to && v[v.len() - 1].time > from)
        .collect();
    v.sort_by(|a, b| {
        a[0].identity
            .cmp(&b[0].identity)
            .then(a[0].time.total_cmp(&b[0].time))
    });
    for v in v {
        let r = |x: &Assignment| {
            let b = x.person.rect;
            format!(
                "{:.2},{:.2} h{:.2}",
                b[0][0] + b[1][0] / 2.,
                b[0][1] + b[1][1] / 2.,
                b[1][1]
            )
        };
        println!(
            "person {:3} piece {:3}: {:6.1}-{:6.1} n{:3}  {} -> {}",
            v[0].identity,
            v[0].track,
            v[0].time,
            v[v.len() - 1].time,
            v.len(),
            r(&v[0]),
            r(&v[v.len() - 1])
        );
    }
}
