//! Everything worth keeping about a clip. Saved by itself, and found again by the video's name and size, so a copy of
//! the same clip in another folder opens with its work intact. The files are the ones the first (Swift) app wrote.

use crate::{
    detect::Frame,
    framing::{Quality, Sample, Settings},
    identity::{Climb, Pin},
    timing::{Rate, Slow},
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq)]
pub enum Codec {
    #[default]
    #[serde(rename = "HEVC")]
    Hevc,
    #[serde(rename = "H.264")]
    H264,
}
impl Codec {
    pub const ALL: [(Self, &'static str); 2] =
        [(Self::Hevc, "HEVC"), (Self::H264, "H.264 (plays anywhere)")];
    pub fn extension(self) -> &'static str {
        if self == Self::Hevc { "mov" } else { "mp4" }
    }
}

/// Work saved by an older version lacks the newer settings; those keep their defaults.
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase", default)]
pub struct Project {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub in_point: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub out_point: Option<f64>,
    /// Everyone found in the analysed frames, so that corrections need no new analysis.
    pub frames: Vec<Frame>,
    /// The first selection and every later correction.
    pub pins: Vec<Pin>,
    pub samples: Vec<Sample>,
    #[serde(rename = "attempts")]
    pub climbs: Vec<Climb>,
    pub follow_next_climber: bool,
    pub framing: Settings,
    pub quality: Quality,
    pub codec: Codec,
    pub rate: Rate,
    pub slow: Vec<Slow>,
    pub slowdown: f64,
    pub skeleton: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lut_path: Option<String>,
    pub lut_intensity: f64,
}
impl Default for Project {
    fn default() -> Self {
        Self {
            in_point: None,
            out_point: None,
            frames: vec![],
            pins: vec![],
            samples: vec![],
            climbs: vec![],
            follow_next_climber: false,
            framing: Settings::default(),
            quality: Quality::default(),
            codec: Codec::default(),
            rate: Rate::default(),
            slow: vec![],
            slowdown: 2.5,
            skeleton: false,
            lut_path: None,
            lut_intensity: 1.,
        }
    }
}

pub enum Loaded {
    Nothing,
    Work(Box<Project>),
    /// Saved work exists but cannot be read. `kept` is where it was put aside, so that new work does not replace it;
    /// nothing means that it could not be moved.
    Unreadable {
        kept: Option<PathBuf>,
        reason: String,
    },
}

pub fn new_id() -> String {
    uuid::Uuid::new_v4().to_string().to_uppercase()
}

/// The app's own folder. CLIMBER_TRACKER_DATA replaces it, for tests.
pub fn data_folder() -> PathBuf {
    std::env::var_os("CLIMBER_TRACKER_DATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            dirs::data_dir()
                .unwrap_or_else(std::env::temp_dir)
                .join("ClimberTracker")
        })
}

impl Project {
    /// Nothing was done with the clip yet. How the crop and colours look does not count: new clips start with the last look.
    pub fn is_untouched(&self) -> bool {
        self.frames.is_empty()
            && self.in_point.is_none()
            && self.out_point.is_none()
            && self.slow.is_empty()
    }

    pub fn file(clip: &Path, folder: &Path) -> std::io::Result<PathBuf> {
        let name = clip.file_name().unwrap_or_default().to_string_lossy();
        Ok(folder.join(format!("{name}-{}.plist", clip.metadata()?.len())))
    }

    pub fn load(clip: &Path, folder: &Path) -> std::io::Result<Loaded> {
        let file = Self::file(clip, folder)?;
        if !file.exists() {
            return Ok(Loaded::Nothing);
        }
        Ok(match plist::from_file::<_, Self>(&file) {
            Ok(project) => Loaded::Work(Box::new(project)),
            Err(error) => {
                let aside = file.with_extension(format!("unreadable-{}.plist", &new_id()[..8]));
                let moved = std::fs::rename(&file, &aside).is_ok();
                Loaded::Unreadable {
                    kept: moved.then_some(aside),
                    reason: error.to_string(),
                }
            }
        })
    }

    /// Writes next to the old file and then replaces it, so a crash never leaves half a file.
    pub fn save(&self, clip: &Path, folder: &Path) -> anyhow::Result<()> {
        std::fs::create_dir_all(folder)?;
        let file = Self::file(clip, folder)?;
        let part = file.with_extension("plist-part");
        plist::to_file_binary(&part, self)?;
        std::fs::rename(part, file)?;
        Ok(())
    }
}

/// Saved work must survive updates of the app, and must never be replaced when it cannot be read.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::framing::Aspect;

    /// A file as version 0.1 wrote it. Do not update it when the format changes: it stands for the files people have.
    const FIXTURE: &[u8] = include_bytes!("../tests/project-0.1.plist");

    struct Folder(PathBuf);
    impl Folder {
        fn new() -> Self {
            let folder = std::env::temp_dir().join(format!("climber-project-{}", new_id()));
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("clip.mov"), "not really a video").unwrap();
            Self(folder)
        }
        fn clip(&self) -> PathBuf {
            self.0.join("clip.mov")
        }
        fn projects(&self) -> PathBuf {
            self.0.join("Projects")
        }
        fn store(&self, data: &[u8]) {
            std::fs::create_dir_all(self.projects()).unwrap();
            std::fs::write(Project::file(&self.clip(), &self.projects()).unwrap(), data).unwrap();
        }
        fn load(&self) -> Option<Project> {
            match Project::load(&self.clip(), &self.projects()).unwrap() {
                Loaded::Work(p) => Some(*p),
                _ => None,
            }
        }
    }
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn opens_work_saved_by_version_01() {
        let folder = Folder::new();
        folder.store(FIXTURE);
        let p = folder.load().unwrap();
        assert_eq!((p.in_point, p.out_point), (Some(3.), Some(42.)));
        assert_eq!(
            (p.frames.len(), p.frames[0].people[0].keypoints.len()),
            (2, 17)
        );
        assert_eq!((p.pins.len(), p.samples.len(), p.climbs.len()), (1, 2, 1));
        assert!(p.follow_next_climber && p.skeleton);
        assert_eq!(
            (p.framing.aspect, p.quality, p.codec, p.rate),
            (Aspect::Square, Quality::Hd, Codec::H264, Rate::Fps24)
        );
        assert_eq!((p.slow[0].start, p.slowdown), (5., 3.));
        assert_eq!(
            (p.lut_path.as_deref(), p.lut_intensity),
            (Some("/tmp/look.cube"), 0.5)
        );
    }

    /// Compared as plists, so that anything which is not written back shows up here.
    #[test]
    fn saves_everything_it_loaded() {
        let folder = Folder::new();
        folder.store(FIXTURE);
        folder
            .load()
            .unwrap()
            .save(&folder.clip(), &folder.projects())
            .unwrap();
        let old = plist::Value::from_reader(std::io::Cursor::new(FIXTURE)).unwrap();
        let new =
            plist::Value::from_file(Project::file(&folder.clip(), &folder.projects()).unwrap())
                .unwrap();
        assert_same(&old, &new, "");
    }
    fn assert_same(a: &plist::Value, b: &plist::Value, at: &str) {
        use plist::Value::*;
        let number = |v: &plist::Value| v.as_real().or(v.as_signed_integer().map(|i| i as f64));
        match (a, b) {
            (Dictionary(x), Dictionary(y)) => {
                assert_eq!(
                    x.keys().collect::<std::collections::BTreeSet<_>>(),
                    y.keys().collect(),
                    "{at}"
                );
                for (key, value) in x {
                    assert_same(value, &y[key.as_str()], &format!("{at}/{key}"))
                }
            }
            (Array(x), Array(y)) => {
                assert_eq!(x.len(), y.len(), "{at}");
                for (i, (p, q)) in x.iter().zip(y).enumerate() {
                    assert_same(p, q, &format!("{at}/{i}"))
                }
            }
            _ => match (number(a), number(b)) {
                (Some(x), Some(y)) => assert!((x - y).abs() < 1e-6, "{at}: {x} and {y}"),
                _ => assert_eq!(a, b, "{at}"),
            },
        }
    }

    #[test]
    fn every_setting_may_be_missing() {
        let folder = Folder::new();
        let all = plist::Value::from_reader(std::io::Cursor::new(FIXTURE))
            .unwrap()
            .into_dictionary()
            .unwrap();
        for key in all.keys() {
            let mut less = all.clone();
            less.remove(key);
            let mut data = vec![];
            plist::Value::Dictionary(less)
                .to_writer_binary(&mut data)
                .unwrap();
            folder.store(&data);
            let p = folder.load().unwrap_or_else(|| panic!("without {key}"));
            assert_eq!(p.frames.len(), if key == "frames" { 0 } else { 2 });
        }
    }

    #[test]
    fn unreadable_work_is_put_aside() {
        let folder = Folder::new();
        folder.store(b"damaged");
        let Loaded::Unreadable {
            kept: Some(kept), ..
        } = Project::load(&folder.clip(), &folder.projects()).unwrap()
        else {
            panic!()
        };
        Project {
            in_point: Some(1.),
            ..Default::default()
        }
        .save(&folder.clip(), &folder.projects())
        .unwrap();
        assert_eq!(std::fs::read(kept).unwrap(), b"damaged");
        assert_eq!(folder.load().unwrap().in_point, Some(1.));
    }

    #[test]
    fn a_clip_without_saved_work_gives_nothing_and_a_failed_save_is_reported() {
        let folder = Folder::new();
        assert!(matches!(
            Project::load(&folder.clip(), &folder.projects()).unwrap(),
            Loaded::Nothing
        ));
        std::fs::write(folder.projects(), "a file where the folder should be").unwrap();
        assert!(
            Project::default()
                .save(&folder.clip(), &folder.projects())
                .is_err()
        );
    }
}
