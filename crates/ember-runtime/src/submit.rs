//! Submitting and presenting frames on a render thread.
//!
//! Turning a recorded frame into GPU commands is not free: `CommandEncoder::finish`
//! is where wgpu validates and translates every pass and draw, and together with
//! `Queue::submit` and presenting it is a large share of a frame's CPU time. None of
//! it needs the game state, so the player hands the recorded encoder (and the
//! swapchain image) to a [`FrameSubmitter`], whose thread finishes, submits and
//! presents it while the player's render thread prepares the next frame (and its
//! main thread simulates the one after).
//!
//! Two points of the next frame have to wait for the render thread:
//!
//! * **Queue writes.** The renderer rewrites its per-frame buffers through the
//!   queue, and queue writes take effect before any command buffer submitted after
//!   them, so they must not happen before the previous frame is submitted. The
//!   renderer calls its queue gate ([`ember_renderer::Renderer::set_queue_gate`])
//!   right before its first write; [`FrameSubmitter::gate`] blocks until the frame in
//!   flight is submitted. Everything before that point (simulation, scene extraction,
//!   culling, batching) overlaps the submission.
//! * **The swapchain.** The next image can only be acquired, and the surface only be
//!   changed, after the previous one is presented: callers [`FrameSubmitter::settle`]
//!   first.
//!
//! Dropping the submitter waits for the frame in flight. The frame keeps its
//! window surface alive ([`SurfaceFrame`]), so the owner may drop the surface
//! first: the last frame of a quitting game still presents.

use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ember_core::profiler;
use ember_renderer::wgpu;
use ember_renderer::{QueueGate, SurfaceFrame};

/// A frame for the render thread.
struct Job {
    encoder: wgpu::CommandEncoder,
    frame: Option<SurfaceFrame>,
}

/// What submitting a frame did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Submitted {
    /// When the submission started.
    pub start: Instant,
    /// How long finishing and submitting the commands took.
    pub submit: Duration,
    /// The swapchain image was presented suboptimal: reconfigure the surface
    /// ([`ember_renderer::WindowSurface::reconfigure`]) before the next acquire.
    pub reconfigure: bool,
}

/// How far the render thread got, shared with [`FrameSubmitter::gate`].
#[derive(Debug, Default)]
struct Progress {
    /// Frames handed to the render thread.
    sent: u64,
    /// Frames it has submitted to the queue.
    submitted: u64,
    /// The render thread is gone: nothing in flight will be submitted.
    stopped: bool,
}

/// [`Progress`] and the condition variable signalled when it changes.
#[derive(Debug, Default)]
struct Shared {
    progress: Mutex<Progress>,
    changed: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Progress> {
        self.progress.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn update(&self, f: impl FnOnce(&mut Progress)) {
        f(&mut self.lock());
        self.changed.notify_all();
    }

    /// Blocks until every frame sent is submitted.
    fn wait_submitted(&self) {
        let mut progress = self.lock();
        if progress.submitted >= progress.sent || progress.stopped {
            return;
        }
        let _scope = profiler::scope("wait for submit");
        while progress.submitted < progress.sent && !progress.stopped {
            progress = self
                .changed
                .wait(progress)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

/// Marks the render thread stopped when it ends, even by panicking, so nothing
/// waits for it forever.
struct StopOnDrop(Arc<Shared>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.update(|p| p.stopped = true);
    }
}

/// Finishes, submits and presents frames on its own thread, one at a time.
#[derive(Debug)]
pub struct FrameSubmitter {
    queue: wgpu::Queue,
    shared: Arc<Shared>,
    jobs: Option<Sender<Job>>,
    done: Receiver<Submitted>,
    in_flight: bool,
    /// Result of a frame submitted on the calling thread (no render thread).
    pending: Option<Submitted>,
    thread: Option<JoinHandle<()>>,
}

/// Finishes, submits and presents one frame; `on_submit` runs as soon as the
/// commands are submitted.
fn run(queue: &wgpu::Queue, job: Job, on_submit: impl FnOnce()) -> Submitted {
    let start = Instant::now();
    {
        let _scope = profiler::scope("renderer: submit");
        queue.submit([job.encoder.finish()]);
    }
    let submit = start.elapsed();
    on_submit();
    let _scope = profiler::scope("present");
    let reconfigure = job.frame.is_some_and(|f| f.present_on(queue));
    Submitted {
        start,
        submit,
        reconfigure,
    }
}

impl FrameSubmitter {
    /// Starts the render thread submitting to `queue`. If the thread cannot be
    /// spawned, frames are submitted on the calling thread instead.
    pub fn new(queue: wgpu::Queue) -> Self {
        let (jobs, job_rx) = mpsc::channel::<Job>();
        let (done_tx, done) = mpsc::channel();
        let thread_queue = queue.clone();
        let shared = Arc::new(Shared::default());
        let stop = StopOnDrop(shared.clone());
        let thread = std::thread::Builder::new()
            .name("ember-submit".into())
            .spawn(move || {
                let stop = stop;
                for job in job_rx {
                    let result = run(&thread_queue, job, || stop.0.update(|p| p.submitted += 1));
                    if done_tx.send(result).is_err() {
                        break;
                    }
                }
            });
        let (jobs, thread) = match thread {
            Ok(handle) => (Some(jobs), Some(handle)),
            Err(e) => {
                log::warn!("no render thread ({e}); submitting frames on the main thread");
                (None, None)
            }
        };
        Self {
            queue,
            shared,
            jobs,
            done,
            in_flight: false,
            pending: None,
            thread,
        }
    }

    /// Is a frame still being submitted?
    pub fn in_flight(&self) -> bool {
        self.in_flight
    }

    /// Hands `encoder` (and the swapchain image it renders to, presented after
    /// the submission) to the render thread. A frame still in flight is settled
    /// first; its result is returned.
    pub fn submit(
        &mut self,
        encoder: wgpu::CommandEncoder,
        frame: Option<SurfaceFrame>,
    ) -> Option<Submitted> {
        let previous = self.settle();
        let job = Job { encoder, frame };
        match &self.jobs {
            Some(jobs) => match jobs.send(job) {
                Ok(()) => {
                    self.shared.update(|p| p.sent += 1);
                    self.in_flight = true;
                }
                Err(mpsc::SendError(job)) => {
                    // The thread is gone (it panicked): submit here from now on.
                    log::error!("the render thread stopped; submitting frames on the main thread");
                    self.jobs = None;
                    self.inline(job);
                }
            },
            None => self.inline(job),
        }
        previous
    }

    /// Submits `job` on this thread; its result is returned by the next settle.
    fn inline(&mut self, job: Job) {
        let result = run(&self.queue, job, || {});
        self.pending = Some(result);
    }

    /// Waits until the frame in flight is submitted and presented, and returns
    /// what happened (`None` when nothing was in flight).
    pub fn settle(&mut self) -> Option<Submitted> {
        if let Some(result) = self.pending.take() {
            return Some(result);
        }
        if !std::mem::take(&mut self.in_flight) {
            return None;
        }
        let _scope = profiler::scope("wait for present");
        self.done.recv().ok()
    }

    /// A queue gate for the renderer ([`ember_renderer::Renderer::set_queue_gate`]):
    /// blocks until the frame in flight is submitted (not necessarily presented).
    /// It can be called from any thread and keeps working after the submitter is
    /// dropped (then it never blocks).
    pub fn gate(&self) -> QueueGate {
        let shared = self.shared.clone();
        Arc::new(move || shared.wait_submitted())
    }
}

impl Drop for FrameSubmitter {
    fn drop(&mut self) {
        // Closing the channel ends the thread after the frame in flight.
        self.jobs = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
