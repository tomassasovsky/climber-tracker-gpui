//! Saves the work on a clip in the background, a second after the last change.

use climber_tracker::project::Project;
use std::{
    path::{Path, PathBuf},
    thread::JoinHandle,
    time::{Duration, Instant},
};

const DELAY: Duration = Duration::from_secs(1);

#[derive(Default)]
pub struct Autosave {
    changed: Option<Instant>,
    writing: Option<JoinHandle<anyhow::Result<()>>>,
}

impl Autosave {
    pub fn changed(&mut self) {
        self.changed = Some(Instant::now())
    }

    /// Whether there was a change since the last call.
    pub fn take_change(&mut self) -> bool {
        self.changed.take().is_some()
    }

    pub fn is_due(&self) -> bool {
        self.changed.is_some_and(|c| c.elapsed() > DELAY)
    }

    pub fn is_written(&self) -> bool {
        self.writing.as_ref().is_some_and(|w| w.is_finished())
    }

    pub fn save(&mut self, project: &Project, clip: &Path, folder: PathBuf) {
        // Nothing done with this clip yet: leave no file behind.
        let has_file = Project::file(clip, &folder).is_ok_and(|f| f.exists());
        if !has_file && project.is_untouched() {
            return;
        }
        let (project, clip) = (project.clone(), clip.to_owned());
        self.writing = Some(std::thread::spawn(move || {
            project.save(&clip, &folder).map_err(Into::into)
        }));
    }

    /// Waits for the file to be written.
    pub fn finish(&mut self) -> anyhow::Result<()> {
        match self.writing.take().map(JoinHandle::join) {
            None => Ok(()),
            Some(Ok(result)) => result,
            Some(Err(_)) => anyhow::bail!("saving ended unexpectedly"),
        }
    }
}
