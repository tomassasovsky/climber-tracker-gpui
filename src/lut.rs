//! 3D LUTs in .cube files.

use std::path::{Path, PathBuf};

pub struct Lut {
    pub name: String,
    pub file: PathBuf,
    pub size: usize,
    /// The fourth number is not used; four fit the processor better than three.
    values: Vec<[f32; 4]>,
}

impl Lut {
    pub fn open(file: &Path) -> anyhow::Result<Self> {
        let mut lut = Self::parse(&String::from_utf8_lossy(&std::fs::read(file)?))?;
        if lut.name.is_empty() {
            lut.name = file
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .into()
        }
        lut.file = file.into();
        Ok(lut)
    }

    pub fn parse(text: &str) -> anyhow::Result<Self> {
        let (mut name, mut size, mut values) = (String::new(), 0, vec![]);
        for line in text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
        {
            let parts: Vec<&str> = line.split_whitespace().collect();
            let numbers = || parts.iter().filter_map(|p| p.parse::<f32>().ok());
            if parts[0].parse::<f32>().is_ok() {
                let v: Vec<f32> = numbers().collect();
                anyhow::ensure!(v.len() == 3, "bad line: {line}");
                values.push([v[0], v[1], v[2], 0.]);
            } else {
                match parts[0].to_uppercase().as_str() {
                    "TITLE" => name = line[5..].trim_matches([' ', '\t', '"']).into(),
                    "LUT_3D_SIZE" => size = parts.get(1).and_then(|s| s.parse().ok()).unwrap_or(0),
                    "LUT_1D_SIZE" => anyhow::bail!("only 3D LUTs are supported"),
                    "DOMAIN_MIN" => anyhow::ensure!(
                        numbers().all(|v| v == 0.),
                        "only LUTs for values from 0 to 1 are supported"
                    ),
                    "DOMAIN_MAX" => anyhow::ensure!(
                        numbers().all(|v| v == 1.),
                        "only LUTs for values from 0 to 1 are supported"
                    ),
                    _ => {}
                }
            }
        }
        anyhow::ensure!(size > 1, "the file has no LUT_3D_SIZE line");
        anyhow::ensure!(size <= 129, "the LUT is too large ({size}³)");
        anyhow::ensure!(
            values.len() == size * size * size,
            "expected {size}³ colours, found {}",
            values.len()
        );
        Ok(Self {
            name,
            file: PathBuf::new(),
            size,
            values,
        })
    }

    /// All colours, red changing fastest.
    pub fn values(&self) -> &[[f32; 4]] {
        &self.values
    }

    /// Interpolates between the eight nearest entries.
    #[inline(always)]
    pub fn apply(&self, c: [f32; 3]) -> [f32; 3] {
        let last = self.size - 1;
        let at = c.map(|v| v.max(0.).min(1.) * last as f32);
        let i = at.map(|v| (v as usize).min(last - 1));
        let f = [
            at[0] - i[0] as f32,
            at[1] - i[1] as f32,
            at[2] - i[2] as f32,
        ];
        let base = i[0] + self.size * (i[1] + self.size * i[2]);
        let (g, b) = (self.size, self.size * self.size);
        // The highest index used, so that the compiler checks once instead of eight times.
        let near = &self.values[base..base + b + g + 2];
        let mix = |p: [f32; 4], q: [f32; 4], f: f32| -> [f32; 4] {
            std::array::from_fn(|k| p[k] + (q[k] - p[k]) * f)
        };
        let row = |o: usize| mix(near[o], near[o + 1], f[0]);
        let [r, g, b, _] = mix(
            mix(row(0), row(g), f[1]),
            mix(row(b), row(b + g), f[1]),
            f[2],
        );
        [r, g, b]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn red_changes_fastest_and_values_between_entries_are_mixed() {
        // Swaps red and blue.
        let mut text = String::from("TITLE \"swap\"\nLUT_3D_SIZE 3\n");
        for b in 0..3 {
            for g in 0..3 {
                for r in 0..3 {
                    text += &format!("{} {} {}\n", b as f32 / 2., g as f32 / 2., r as f32 / 2.)
                }
            }
        }
        let lut = Lut::parse(&text).unwrap();
        assert_eq!(lut.name, "swap");
        let out = lut.apply([0.1, 0.6, 0.95]);
        for (a, b) in out.iter().zip([0.95, 0.6, 0.1]) {
            assert!((a - b).abs() < 1e-5)
        }
        assert!(Lut::parse("LUT_3D_SIZE 3\n0 0 0\n").is_err());
    }
}
