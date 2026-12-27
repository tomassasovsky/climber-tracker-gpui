//! Exports run one after another in the background, so the app stays usable and several clips can be lined up.

use climber_tracker::{
    analysis::Control,
    render::{Request, Stopped, export},
};
use gpui::{Context, EventEmitter, TaskExt as _};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
    },
};

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Waiting,
    Running,
    Done,
    Failed(String),
}

pub struct Item {
    pub id: usize,
    pub request: Request,
    pub state: State,
}

pub enum Event {
    /// An export ended by itself; one that the user stopped is not reported.
    Finished {
        file: PathBuf,
        error: Option<String>,
    },
    /// Nothing is left to do. This file was written last.
    AllDone(PathBuf),
}
impl EventEmitter<Event> for Queue {}

#[derive(Default)]
pub struct Queue {
    pub items: Vec<Item>,
    next: usize,
    stop: Arc<AtomicBool>,
    progress: Arc<AtomicU32>,
    thread: Option<std::thread::JoinHandle<()>>,
    /// The last file that was completed, to show when the queue is empty.
    last: Option<PathBuf>,
}

impl Queue {
    pub fn is_running(&self) -> bool {
        self.items.iter().any(|i| i.state == State::Running)
    }
    pub fn waiting(&self) -> bool {
        self.items.iter().any(|i| i.state == State::Waiting)
    }
    pub fn finished(&self) -> bool {
        self.items
            .iter()
            .any(|i| matches!(i.state, State::Done | State::Failed(_)))
    }
    /// From 0 to 1, of the export that is running.
    pub fn progress(&self) -> f32 {
        f32::from_bits(self.progress.load(Relaxed))
    }

    pub fn add(&mut self, request: Request) {
        self.next += 1;
        self.items.push(Item {
            id: self.next,
            request,
            state: State::Waiting,
        });
    }

    /// Still to be written to this file.
    pub fn will_write(&self, file: &Path) -> bool {
        self.items
            .iter()
            .any(|i| i.request.output == file && matches!(i.state, State::Waiting | State::Running))
    }

    /// A file name that is neither on disk nor already queued.
    pub fn free_name(&self, file: PathBuf) -> PathBuf {
        let (stem, extension) = (
            file.file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            file.extension()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
        );
        std::iter::once(file.clone())
            .chain((2..).map(|n| file.with_file_name(format!("{stem}-{n}.{extension}"))))
            .find(|f| !f.exists() && !self.items.iter().any(|i| i.request.output == *f))
            .expect("some number is free")
    }

    /// The running export stops first and then leaves the list.
    pub fn remove(&mut self, id: usize) {
        if self
            .items
            .iter()
            .any(|i| i.id == id && i.state == State::Running)
        {
            self.stop.store(true, Relaxed)
        } else {
            self.items.retain(|i| i.id != id)
        }
    }
    pub fn clear_finished(&mut self) {
        self.items
            .retain(|i| matches!(i.state, State::Waiting | State::Running))
    }
    /// Stops the running export and waits a moment, so that it can remove its unfinished file.
    pub fn abandon(&self) {
        self.stop.store(true, Relaxed);
        let began = std::time::Instant::now();
        while self.thread.as_ref().is_some_and(|t| !t.is_finished())
            && began.elapsed().as_secs() < 3
        {
            std::thread::sleep(std::time::Duration::from_millis(10))
        }
    }

    pub fn start(&mut self, cx: &mut Context<Self>) {
        if self.is_running() {
            return;
        }
        cx.notify();
        let Some(item) = self.items.iter_mut().find(|i| i.state == State::Waiting) else {
            if let Some(file) = self.last.take() {
                cx.emit(Event::AllDone(file))
            }
            return;
        };
        item.state = State::Running;
        let (id, request) = (item.id, item.request.clone());
        (self.stop, self.progress) = Default::default();
        let progress = self.progress.clone();
        let control = Control {
            progress: Arc::new(move |p| progress.store((p as f32).to_bits(), Relaxed)),
            stop: self.stop.clone(),
        };
        let (done, result) = flume::bounded(1);
        self.thread = Some(std::thread::spawn(move || {
            // Nobody is waiting any more if the app is quitting.
            done.send(export(&request, &control)).ok();
        }));
        cx.spawn(async move |queue, cx| {
            let result = result.recv_async().await;
            queue.update(cx, |queue, cx| {
                let Some(at) = queue.items.iter().position(|i| i.id == id) else {
                    return;
                };
                let state = match result {
                    Ok(Ok(report)) => {
                        log::info!("{report:?}");
                        State::Done
                    }
                    Ok(Err(error)) if error.is::<Stopped>() => {
                        queue.items.remove(at);
                        return queue.start(cx);
                    }
                    Ok(Err(error)) => State::Failed(format!("{error:#}")),
                    Err(_) => State::Failed("the export ended unexpectedly".into()),
                };
                let file = queue.items[at].request.output.clone();
                let error = match &state {
                    State::Failed(error) => Some(error.clone()),
                    _ => None,
                };
                if error.is_none() {
                    queue.last = Some(file.clone())
                }
                cx.emit(Event::Finished { file, error });
                queue.items[at].state = state;
                queue.start(cx);
            })
        })
        .detach_and_log_err(cx);
    }
}
