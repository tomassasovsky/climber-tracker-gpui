//! Turning the current work, or each climb, into video files.

use super::{
    Studio, name_of, plural,
    tracking::{note, pin_for},
};
use climber_tracker::{
    framing::{CropPath, Sample},
    render::Request,
};
use gpui::{Context, PromptLevel, TaskExt as _, Window};
use std::{
    path::{Path, PathBuf},
    sync::atomic::Ordering::Relaxed,
};

impl Studio {
    /// Queues each climb as its own file, following its own climber.
    pub fn export_climbs(&mut self, cx: &mut Context<Self>) {
        if self.project.climbs.is_empty() || self.is_busy() {
            return;
        }
        self.ask_for_path(true, "Export Here", cx, |studio, folder, cx| {
            studio.export_climbs_to(folder, cx)
        });
    }

    pub fn export_climbs_to(&mut self, folder: PathBuf, cx: &mut Context<Self>) {
        let Some(clip) = &self.clip else { return };
        let (path, info, frames) = (
            clip.path.clone(),
            clip.player.info.clone(),
            self.project.frames.clone(),
        );
        let jobs: Vec<_> = self
            .project
            .climbs
            .iter()
            .filter_map(|c| Some((pin_for(c)?, self.span(c))))
            .collect();
        self.start(
            "Preparing the climbs",
            cx,
            move |finder, control| {
                let mut ready = vec![];
                for (i, (pin, span)) in jobs.iter().enumerate() {
                    let followed = finder.follow(
                        &path,
                        &info,
                        frames.clone(),
                        std::slice::from_ref(pin),
                        &Default::default(),
                        control,
                    );
                    if control.stop.load(Relaxed) {
                        return Ok(None);
                    }
                    (control.progress)((i + 1) as f64 / jobs.len() as f64);
                    ready.push((followed.samples, *span, followed.problem));
                }
                Ok(Some(ready))
            },
            move |studio, result, cx| match result {
                Err(error) => studio.status = format!("Could not prepare the climbs: {error}"),
                Ok(None) => studio.status = "Stopped.".into(),
                Ok(Some(ready)) => {
                    let problem = ready.iter().find_map(|r| r.2.clone());
                    studio.status =
                        format!("Queued {}.{}", plural(ready.len(), "climb"), note(&problem));
                    let stem = studio
                        .clip
                        .as_ref()
                        .map(|c| {
                            c.path
                                .file_stem()
                                .unwrap_or_default()
                                .to_string_lossy()
                                .into_owned()
                        })
                        .unwrap_or_default();
                    for (i, (samples, (start, end), _)) in ready.into_iter().enumerate() {
                        let name =
                            format!("{stem}-climb{}.{}", i + 1, studio.project.codec.extension());
                        let file = studio.queue.read(cx).free_name(folder.join(name));
                        if let Some(request) = studio.request(file, start, end, samples) {
                            studio.queue.update(cx, |q, _| q.add(request))
                        }
                    }
                    studio.queue.update(cx, |q, cx| q.start(cx));
                }
            },
        );
    }

    pub fn output_size(&self) -> (usize, usize) {
        let (w, h) = self.size();
        CropPath::output_size(w, h, self.project.framing.aspect, self.project.quality)
    }

    pub(super) fn request(
        &self,
        output: PathBuf,
        start: f64,
        end: f64,
        samples: Vec<Sample>,
    ) -> Option<Request> {
        let p = &self.project;
        Some(Request {
            clip: self.clip.as_ref()?.path.clone(),
            output,
            start,
            end,
            samples,
            framing: p.framing.clone(),
            quality: p.quality,
            codec: p.codec,
            rate: p.rate,
            slow: p.slow.clone(),
            slowdown: p.slowdown,
            skeleton: p.skeleton,
            lut: self.lut.clone(),
            lut_intensity: p.lut_intensity,
            encoder: None,
        })
    }

    /// `now` false only lines it up, so more clips can be added before starting.
    pub fn ask_to_export(&mut self, now: bool, cx: &mut Context<Self>) {
        let Some(clip) = &self.clip else { return };
        let name = format!(
            "{}-tracked.{}",
            clip.path.file_stem().unwrap_or_default().to_string_lossy(),
            self.project.codec.extension()
        );
        let file = cx.prompt_for_new_path(clip.path.parent().unwrap_or(Path::new("")), Some(&name));
        cx.spawn(async move |studio, cx| {
            if let Some(file) = file.await?? {
                studio.update(cx, |studio, cx| {
                    studio.export_to(file, now, cx);
                    cx.notify()
                })?;
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    pub fn export_to(&mut self, mut file: PathBuf, now: bool, cx: &mut Context<Self>) {
        let Some(clip) = &self.clip else { return };
        let wanted = self.project.codec.extension();
        if !file
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case(wanted))
        {
            let name = format!("{}.{wanted}", name_of(&file));
            file = file.with_file_name(name);
            // The dialog only asked about the name without the ending.
            file = self.queue.read(cx).free_name(file);
        }
        let same = |a: &Path, b: &Path| {
            a == b
                || a.canonicalize()
                    .is_ok_and(|a| b.canonicalize().is_ok_and(|b| a == b))
        };
        if same(&file, &clip.path) {
            self.status = "Choose another name: that is the original video.".into();
            return;
        }
        if self.queue.read(cx).will_write(&file) {
            self.status = format!(
                "{} is already in the queue. Choose another name.",
                name_of(&file)
            );
            return;
        }
        let (start, end) = self.range();
        let Some(request) = self.request(file.clone(), start, end, self.project.samples.clone())
        else {
            return;
        };
        self.pause();
        self.status = if now {
            format!("Exporting {}. You can keep working.", name_of(&file))
        } else {
            format!("Added {} to the queue.", name_of(&file))
        };
        self.queue.update(cx, |queue, cx| {
            queue.add(request);
            if now {
                queue.start(cx)
            }
        });
    }

    /// True if the app may close now. Otherwise it asks first.
    pub fn may_quit(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.quitting || !self.queue.read(cx).is_running() {
            return true;
        }
        if std::mem::replace(&mut self.asking, true) {
            return false;
        }
        let answer = window.prompt(
            PromptLevel::Warning,
            "An export is still running",
            Some("Quitting now stops it, and the unfinished file is lost."),
            &["Keep Exporting", "Quit"],
            cx,
        );
        cx.spawn(async move |studio, cx| {
            let quit = answer.await == Ok(1);
            studio.update(cx, |studio, cx| {
                studio.asking = false;
                if quit {
                    studio.quitting = true;
                    cx.quit()
                }
            })
        })
        .detach_and_log_err(cx);
        false
    }
}
