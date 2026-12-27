use climber_tracker::{detect::Frame, identity::*};
fn main() {
    for file in std::env::args().skip(1) {
        let f: Vec<Frame> = plist::from_file(&file).unwrap();
        println!(
            "{}: {}",
            file.rsplit('/').next().unwrap(),
            climbs(&f, 0.75, &Settings::default())
                .iter()
                .map(|c| format!(
                    "{:.0}-{:.0}({})",
                    c.start,
                    c.end,
                    c.samples.iter().filter(|s| s.rect.is_some()).count()
                ))
                .collect::<Vec<_>>()
                .join(" ")
        );
    }
}
