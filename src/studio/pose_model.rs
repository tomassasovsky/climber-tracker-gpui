//! Finds the pose model on disk and loads it when it is first needed.

use anyhow::Context as _;
use climber_tracker::{analysis::Finder, detect::Engine};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

/// Copies share the loaded model.
#[derive(Clone)]
pub struct PoseModel {
    file: Option<PathBuf>,
    loaded: Arc<Mutex<Option<Finder>>>,
}

impl PoseModel {
    pub fn locate() -> Self {
        Self {
            file: find_model(),
            loaded: Arc::default(),
        }
    }

    pub fn is_missing(&self) -> bool {
        self.file.is_none()
    }

    /// Runs `job` with the model, loading it first if needed. One job at a time.
    pub fn with<T>(&self, job: impl FnOnce(&mut Finder) -> anyhow::Result<T>) -> anyhow::Result<T> {
        // If an earlier job crashed, the model is loaded again.
        let mut loaded = self.loaded.lock().unwrap_or_else(|broken| {
            let mut loaded = broken.into_inner();
            *loaded = None;
            loaded
        });
        let finder = match &mut *loaded {
            Some(finder) => finder,
            empty => empty.insert(load_finder(self.file.as_deref())?),
        };
        job(finder)
    }
}

/// The pose model: next to the program, in the app's resources, or in the source folder while developing.
fn find_model() -> Option<PathBuf> {
    const NAME: &str = "yolo26s-pose.onnx";
    let program = std::env::current_exe()
        .ok()
        .and_then(|p| p.canonicalize().ok());
    let folder = program.as_deref().and_then(Path::parent);
    let candidates = [
        std::env::var_os("CLIMBER_TRACKER_MODEL").map(PathBuf::from),
        folder.map(|f| f.join(NAME)),
        folder.map(|f| f.join("../Resources").join(NAME)),
        folder.map(|f| f.join("../share/climber-tracker").join(NAME)),
        Some(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("models")
                .join(NAME),
        ),
    ];
    candidates.into_iter().flatten().find(|f| f.is_file())
}

fn load_finder(model: Option<&Path>) -> anyhow::Result<Finder> {
    let model = model.context("the pose model yolo26s-pose.onnx is missing")?;
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    let cache = dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("ClimberTracker");
    if cfg!(target_os = "macos") {
        Finder::new(model, &cache, &[Engine::CoreMlGpu; 2], 1, 4)
    } else {
        let engines = (cores / 4).clamp(1, 4);
        Finder::new(
            model,
            &cache,
            &vec![Engine::Cpu; engines],
            (cores / engines).max(1),
            4,
        )
    }
}
