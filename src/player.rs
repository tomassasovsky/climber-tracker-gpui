//! Decodes a clip on background threads and decides which picture is due.

use crate::{
    painter::{Image, Painter},
    speaker::Speaker,
};
use climber_tracker::{
    render::Shot,
    source::{Info, Source},
    timing::{Slow, TimeMap},
};
use ffmpeg_next::frame::Video;
use gpui::RenderImage;
use parking_lot::Mutex;
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

/// Tells what to show of the frame at a time of the clip.
pub type View = Arc<dyn Fn(f64) -> Shot + Send + Sync>;

/// A decoded frame that is only read from now on, so several threads may share it.
struct Frame(Video);
// SAFETY: nothing changes the frame any more, and FFmpeg counts references to its memory safely across threads.
unsafe impl Sync for Frame {}

struct Picture {
    time: f64,
    generation: u64,
    image: Image,
    frame: Arc<Frame>,
    ms: f32,
}
struct Seek {
    time: f64,
    exact: bool,
    generation: u64,
}

/// What happened while playing.
#[derive(Default)]
pub struct Meter {
    pub shown: u32,
    pub skipped: u32,
    draw_ms: Vec<f32>,
    gaps_ms: Vec<f32>,
    last: Option<Instant>,
}

pub struct Player {
    pub info: Info,
    clip: PathBuf,
    pictures: flume::Receiver<Picture>,
    seeks: flume::Sender<Seek>,
    /// Pictures from before the last seek carry an older number.
    generation: Arc<AtomicU64>,
    view: Arc<Mutex<View>>,
    redraws: flume::Sender<(Arc<Frame>, f64, u64)>,
    redrawn: flume::Receiver<(Picture, u64)>,
    /// Counts changes of the view while paused; `shown_look` is the one on screen.
    look: u64,
    shown_look: u64,
    current: Option<Picture>,
    waiting: Option<Picture>,
    /// Pictures that left the screen and must be freed there.
    pub stale: Vec<Arc<RenderImage>>,
    playing: bool,
    step: bool,
    /// The moment playback started. None until the first picture after a seek.
    began: Option<Instant>,
    map: TimeMap,
    /// The time of the clip that should be on screen, while playing: pictures from before it are not worth drawing.
    due: Arc<AtomicU64>,
    speaker: Option<Speaker>,
    pub silent: bool,
    target: f64,
    exact: bool,
    pub meter: Meter,
}

fn picture(
    frame: Arc<Frame>,
    time: f64,
    generation: u64,
    view: &Mutex<View>,
    painter: &Painter,
) -> anyhow::Result<Picture> {
    let began = Instant::now();
    let view = view.lock().clone();
    Ok(Picture {
        time,
        generation,
        image: painter.paint(&frame.0, &view(time))?,
        frame,
        ms: began.elapsed().as_secs_f32() * 1000.,
    })
}

impl Player {
    pub fn open(clip: &Path, view: View) -> anyhow::Result<Self> {
        let mut source = Source::open(clip, false, false)?;
        anyhow::ensure!(source.info.duration > 0., "the video has no length");
        let painter = Arc::new(Painter::new(&mut source));
        let info = source.info.clone();
        let view = Arc::new(Mutex::new(view));
        let generation = Arc::new(AtomicU64::new(0));
        let (seeks, seek_rx) = flume::unbounded::<Seek>();
        let (raw_tx, raw_rx) = flume::bounded::<(Video, f64, u64)>(3);
        let (picture_tx, pictures) = flume::bounded::<Picture>(5);

        std::thread::Builder::new()
            .name("decode".into())
            .spawn(move || {
                let (mut current, mut from, mut ended) = (0, f64::MIN, true);
                // Nothing was found yet since the last seek.
                let mut sought = false;
                loop {
                    // While nothing is left to decode, wait for a seek.
                    let seek = if ended {
                        seek_rx.recv().ok()
                    } else {
                        seek_rx.try_recv().ok()
                    };
                    if seek_rx.is_disconnected() && seek.is_none() {
                        return;
                    }
                    // Only the latest of several waiting seeks matters.
                    if let Some(seek) = seek_rx.try_iter().last().or(seek) {
                        ended = source.seek(seek.time).is_err();
                        current = seek.generation;
                        sought = true;
                        from = if seek.exact {
                            seek.time - 0.5 / source.info.fps
                        } else {
                            f64::MIN
                        };
                        continue;
                    }
                    // A clip can say it is longer than its last frame. That frame is then the one to show.
                    let found = match source.next(from) {
                        Ok(None) if sought => source.last_frame(),
                        found => found,
                    };
                    sought = false;
                    match found {
                        Ok(Some((frame, time))) => {
                            let mut item = (frame, time, current);
                            // Stay able to notice a seek while the screen is not asking for more.
                            while let Err(error) =
                                raw_tx.send_timeout(item, Duration::from_millis(4))
                            {
                                match error {
                                    flume::SendTimeoutError::Timeout(back)
                                        if seek_rx.is_empty() =>
                                    {
                                        item = back
                                    }
                                    flume::SendTimeoutError::Timeout(_) => break,
                                    flume::SendTimeoutError::Disconnected(_) => return,
                                }
                            }
                        }
                        Ok(None) => ended = true,
                        Err(error) => {
                            log::error!("decoding stopped: {error}");
                            ended = true
                        }
                    }
                }
            })?;

        let redrawer = painter.clone();
        let due = Arc::new(AtomicU64::new(0f64.to_bits()));
        let (latest, views, late, frame_time) =
            (generation.clone(), view.clone(), due.clone(), 1. / info.fps);
        std::thread::Builder::new()
            .name("draw".into())
            .spawn(move || {
                let mut left_out = 0;
                for (frame, time, generation) in raw_rx {
                    if generation != latest.load(SeqCst) {
                        continue;
                    }
                    // Too late to be seen. Some are still drawn, so that the picture never stands still.
                    if time + frame_time < f64::from_bits(late.load(SeqCst)) && left_out < 5 {
                        left_out += 1;
                        continue;
                    }
                    left_out = 0;
                    let mut ready =
                        match picture(Arc::new(Frame(frame)), time, generation, &views, &painter) {
                            Ok(ready) => ready,
                            Err(error) => {
                                log::error!("{error}");
                                return;
                            }
                        };
                    while let Err(error) = picture_tx.send_timeout(ready, Duration::from_millis(4))
                    {
                        match error {
                            flume::SendTimeoutError::Timeout(back)
                                if back.generation == latest.load(SeqCst) =>
                            {
                                ready = back
                            }
                            flume::SendTimeoutError::Timeout(_) => break,
                            flume::SendTimeoutError::Disconnected(_) => return,
                        }
                    }
                }
            })?;

        // Draws the paused frame again when the view changes, without decoding anything.
        let (redraws, redraw_rx) = flume::unbounded::<(Arc<Frame>, f64, u64)>();
        let (redrawn_tx, redrawn) = flume::unbounded();
        let (latest, views) = (generation.clone(), view.clone());
        std::thread::Builder::new()
            .name("redraw".into())
            .spawn(move || {
                while let Ok(first) = redraw_rx.recv() {
                    let (frame, time, look) = redraw_rx.try_iter().last().unwrap_or(first);
                    let generation = latest.load(SeqCst);
                    let Ok(ready) = picture(frame, time, generation, &views, &redrawer) else {
                        continue;
                    };
                    if redrawn_tx.send((ready, look)).is_err() {
                        return;
                    }
                }
            })?;
        let map = TimeMap::new(0., info.duration, &[], 1.);
        let mut player = Self {
            info,
            clip: clip.into(),
            pictures,
            seeks,
            generation,
            view,
            redraws,
            redrawn,
            look: 0,
            shown_look: 0,
            current: None,
            waiting: None,
            stale: vec![],
            playing: false,
            step: false,
            began: None,
            map,
            due,
            speaker: None,
            silent: false,
            target: 0.,
            exact: true,
            meter: Meter::default(),
        };
        player.seek(0., true);
        Ok(player)
    }

    /// Where the playhead is: the picture on screen, or the one that was asked for.
    pub fn time(&self) -> f64 {
        match &self.current {
            Some(p) if self.arrived() => p.time.max(0.),
            _ => self.target,
        }
    }
    pub fn image(&self) -> Option<Image> {
        self.current.as_ref().map(|p| p.image.clone())
    }
    /// Every picture that the window has to free, when the player is no longer used.
    pub fn take_bitmaps(&mut self) -> Vec<Arc<RenderImage>> {
        if let Some(picture) = self.current.take() {
            self.retire(picture.image)
        }
        std::mem::take(&mut self.stale)
    }
    fn retire(&mut self, image: Image) {
        match image {
            Image::Bitmap(image) => self.stale.push(image),
            #[cfg(target_os = "macos")]
            Image::Surface(_) => {}
        }
    }
    pub fn is_playing(&self) -> bool {
        self.playing
    }

    fn arrived(&self) -> bool {
        self.current
            .as_ref()
            .is_some_and(|p| p.generation == self.generation.load(SeqCst))
    }
    /// False while a picture is on its way.
    pub fn settled(&self) -> bool {
        self.arrived() && !self.step && self.shown_look == self.look
    }

    /// `exact: false` stops at the keyframe before `time`, which is quicker.
    pub fn seek(&mut self, time: f64, exact: bool) {
        self.target = time.clamp(0., (self.info.duration - 0.5 / self.info.fps).max(0.));
        self.exact = exact;
        self.due.store(0f64.to_bits(), SeqCst);
        (self.began, self.waiting, self.step, self.speaker) = (None, None, false, None);
        // The new picture is drawn with the latest view.
        self.shown_look = self.look;
        let generation = self.generation.fetch_add(1, SeqCst) + 1;
        let seek = Seek {
            time: self.target,
            exact,
            generation,
        };
        if self.seeks.send(seek).is_err() {
            log::error!("the decoder has stopped, so the picture cannot change")
        }
    }

    /// Draws the picture on screen again, with the latest view.
    fn redraw(&mut self) {
        let Some(picture) = &self.current else { return };
        self.look += 1;
        let request = (picture.frame.clone(), picture.time, self.look);
        if self.redraws.send(request).is_err() {
            log::error!("the drawing thread has stopped, so the picture cannot change")
        }
    }

    pub fn set_view(&mut self, view: View) {
        *self.view.lock() = view;
        if self.playing {
            return;
        }
        // A picture on its way may already have been drawn with the old view.
        if !self.arrived() {
            return self.seek(self.target, self.exact);
        }
        self.redraw();
    }

    pub fn play(&mut self, slow: &[Slow], slowdown: f64) {
        if self.playing {
            return;
        }
        let start = if self.time() >= self.info.duration - 2. / self.info.fps {
            0.
        } else {
            self.time()
        };
        // Pictures prepared before the view changed must not be shown.
        if self.look > 0 || start == 0. || !self.arrived() {
            self.seek(start, true);
            self.look = 0;
            self.shown_look = 0
        }
        (self.playing, self.began, self.step, self.meter) = (true, None, false, Meter::default());
        self.map = TimeMap::new(start, self.info.duration, slow, slowdown);
        self.speaker = (!self.silent).then(|| Speaker::new(self.clip.clone(), self.map.clone()));
    }

    pub fn pause(&mut self) {
        if !std::mem::take(&mut self.playing) {
            return;
        }
        (self.began, self.speaker) = (None, None);
        self.due.store(0f64.to_bits(), SeqCst);
        // The picture on screen may have been drawn small, for speed.
        self.redraw();
        let m = &mut self.meter;
        log::info!(
            "{} shown, {} skipped, typical {:.1} ms between pictures, 99% {:.1}, longest {:.1}; drawing {:.1} ms, 99% {:.1}",
            m.shown,
            m.skipped,
            at(&mut m.gaps_ms, 0.5),
            at(&mut m.gaps_ms, 0.99),
            at(&mut m.gaps_ms, 1.),
            at(&mut m.draw_ms, 0.5),
            at(&mut m.draw_ms, 0.99)
        );
    }

    pub fn step(&mut self, frames: i32) {
        self.pause();
        if frames == 1 && self.look == 0 && self.arrived() {
            self.step = true;
            return;
        }
        let time = self.time() + frames as f64 / self.info.fps;
        self.seek(time, true);
        (self.look, self.shown_look) = (0, 0);
    }

    /// Takes the picture that is due now. Runs once for every refresh of the screen.
    pub fn tick(&mut self) {
        let (now, generation) = (Instant::now(), self.generation.load(SeqCst));
        let mut replaced = 0;
        loop {
            if self.waiting.is_none() {
                self.waiting = self
                    .pictures
                    .try_iter()
                    .find(|p| p.generation == generation)
            }
            let Some(next) = self.waiting.take() else {
                break;
            };
            let first = !self.arrived();
            let due = match self.began {
                _ if first || self.step => true,
                _ if !self.playing => false,
                Some(began) => next.time <= self.map.source((now - began).as_secs_f64()) + 0.001,
                None => true,
            };
            if !due {
                self.waiting = Some(next);
                break;
            }
            if self.playing && self.began.is_none() {
                self.began = Some(now);
                if let Some(speaker) = &self.speaker {
                    speaker.begin(now)
                }
            }
            self.step = false;
            if self.playing && !first {
                replaced += 1;
                self.meter.draw_ms.push(next.ms)
            }
            if let Some(old) = self.current.replace(next) {
                self.retire(old.image)
            }
        }
        while let Ok((picture, look)) = self.redrawn.try_recv() {
            let wanted = !self.playing
                && look == self.look
                && self.current.as_ref().is_some_and(|p| {
                    p.time == picture.time && Arc::ptr_eq(&p.frame, &picture.frame)
                });
            let replaced = if wanted {
                self.shown_look = look;
                self.current.replace(picture).expect("checked").image
            } else {
                picture.image
            };
            self.retire(replaced);
        }
        if let (Some(began), Some(shown)) = (self.began, self.current.as_ref().map(|p| p.time)) {
            let due = self.map.source((now - began).as_secs_f64());
            self.due.store(due.to_bits(), SeqCst);
            // Far behind: this computer cannot keep up, so go on from here instead of running further away.
            if due - shown > 1. && due < self.info.duration {
                let began = began + Duration::from_secs_f64(due - shown);
                self.began = Some(began);
                if let Some(speaker) = &self.speaker {
                    speaker.begin(began)
                }
            }
        }
        if replaced > 0 {
            self.meter.shown += 1;
            self.meter.skipped += replaced - 1;
            if let Some(last) = self.meter.last.replace(now) {
                self.meter.gaps_ms.push((now - last).as_secs_f32() * 1000.)
            }
        }
        if self.playing
            && self
                .began
                .is_some_and(|b| self.map.source((now - b).as_secs_f64()) >= self.info.duration)
        {
            self.pause()
        }
    }
}

fn at(values: &mut [f32], part: f32) -> f32 {
    if values.is_empty() {
        return f32::NAN;
    }
    values.sort_by(f32::total_cmp);
    values[((values.len() - 1) as f32 * part) as usize]
}
