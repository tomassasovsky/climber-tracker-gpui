//! Plays the clip's sound along with the picture.

use climber_tracker::{sound::Reader, timing::TimeMap};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use parking_lot::Mutex;
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

/// Sound from one moment of the clip onwards. Prepared at once, silent until `begin`, and ends when dropped.
pub struct Speaker {
    shared: Arc<Shared>,
}

#[derive(Default)]
struct Shared {
    stop: AtomicBool,
    play: Mutex<Play>,
}

#[derive(Default)]
struct Play {
    began: Option<Instant>,
    /// Stereo samples waiting to be played, and how many pairs were played or skipped.
    waiting: VecDeque<f32>,
    passed: u64,
}

impl Speaker {
    pub fn new(clip: PathBuf, map: TimeMap) -> Self {
        let shared = Arc::new(Shared::default());
        let ours = shared.clone();
        std::thread::spawn(move || {
            if let Err(error) = run(&clip, &map, &ours) {
                log::warn!("no sound: {error}")
            }
        });
        Self { shared }
    }

    /// The first picture appeared at this moment.
    pub fn begin(&self, at: Instant) {
        self.shared.play.lock().began = Some(at)
    }
}
impl Drop for Speaker {
    fn drop(&mut self) {
        self.shared.stop.store(true, Relaxed)
    }
}

fn run(clip: &std::path::Path, map: &TimeMap, shared: &Arc<Shared>) -> anyhow::Result<()> {
    let device = cpal::default_host()
        .default_output_device()
        .ok_or_else(|| anyhow::anyhow!("no output device"))?;
    let supported = device.default_output_config()?;
    let config: cpal::StreamConfig = supported.config();
    let (rate, channels) = (config.sample_rate, config.channels as usize);
    let Some(mut reader) = Reader::open(clip, &map.pieces, Some(rate), true, None)? else {
        return Ok(());
    };
    let ours = shared.clone();
    let stream = device.build_output_stream(
        config,
        move |out: &mut [f32], _: &cpal::OutputCallbackInfo| {
            out.fill(0.);
            let mut play = ours.play.lock();
            let Some(began) = play.began else { return };
            if ours.stop.load(Relaxed) {
                return;
            }
            // Follow the picture's clock: skip what is late, wait when early.
            let due = (began.elapsed().as_secs_f64() * rate as f64) as u64;
            let slack = rate as u64 / 25;
            if play.passed > due + slack {
                return;
            }
            if play.passed + slack < due {
                let late = ((due - play.passed) as usize).min(play.waiting.len() / 2);
                play.waiting.drain(..late * 2);
                play.passed += late as u64;
            }
            for frame in out.chunks_exact_mut(channels) {
                let (Some(left), Some(right)) =
                    (play.waiting.pop_front(), play.waiting.pop_front())
                else {
                    break;
                };
                play.passed += 1;
                if channels == 1 {
                    frame[0] = (left + right) / 2.
                } else {
                    (frame[0], frame[1]) = (left, right)
                }
            }
        },
        |error| log::warn!("sound: {error}"),
        None,
    )?;
    stream.play()?;
    while !shared.stop.load(Relaxed) {
        if shared.play.lock().waiting.len() > rate as usize * 2 {
            std::thread::sleep(Duration::from_millis(20));
            continue;
        }
        let Some(sound) = reader.next()? else {
            std::thread::sleep(Duration::from_millis(50));
            continue;
        };
        let (left, right) = (sound.plane::<f32>(0), sound.plane::<f32>(1));
        shared
            .play
            .lock()
            .waiting
            .extend(left.iter().zip(right).flat_map(|(l, r)| [*l, *r]));
    }
    Ok(())
}
