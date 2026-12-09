//! One long-lived thread that runs a job at a time handed over from another thread.
//!
//! The player prepares and records each frame on a second thread while its main thread
//! simulates the next step. It used to spawn that thread anew every frame (a scoped
//! thread borrowing the GPU state), which cost a thread creation per frame and, worse,
//! left GPU drivers with one more dead thread that had used them every frame. After a few
//! hundred thousand frames NVIDIA's Vulkan driver (580.x) spun for minutes in its own
//! teardown when the game quit (Truck Town's benchmark: 200,000 threads in two minutes).
//! A [`Worker`] keeps one thread for the whole run instead: the caller moves the job's
//! inputs to it ([`Worker::start`]), does its own work, and takes the output back
//! ([`Worker::finish`]). Moving owned values keeps this free of `unsafe` lifetime tricks.
//!
//! Dropping a worker stops and joins its thread, so its owner decides when the thread
//! ends: before the GPU device it used is destroyed, never concurrently with it (see
//! `ember_renderer::context` on thread exits during device teardown).

use std::panic::AssertUnwindSafe;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::JoinHandle;

/// Runs `F` on its own thread, one input at a time (see the module docs).
pub struct Worker<I, O> {
    inputs: Option<Sender<I>>,
    outputs: Receiver<std::thread::Result<O>>,
    thread: Option<JoinHandle<()>>,
    /// Inputs sent whose output has not been taken yet.
    pending: usize,
}

impl<I, O> std::fmt::Debug for Worker<I, O> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Worker")
            .field("pending", &self.pending)
            .finish_non_exhaustive()
    }
}

impl<I: Send + 'static, O: Send + 'static> Worker<I, O> {
    /// Starts a thread named `name` that applies `job` to every input it receives.
    ///
    /// A panic inside `job` is caught and handed to [`Self::finish`]; the thread keeps
    /// serving later inputs.
    pub fn spawn(
        name: &str,
        mut job: impl FnMut(I) -> O + Send + 'static,
    ) -> std::io::Result<Self> {
        let (inputs, receive) = mpsc::channel::<I>();
        let (send, outputs) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || {
                for input in receive {
                    let output = std::panic::catch_unwind(AssertUnwindSafe(|| job(input)));
                    if send.send(output).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self {
            inputs: Some(inputs),
            outputs,
            thread: Some(thread),
            pending: 0,
        })
    }

    /// Hands `input` to the thread. Gives it back if the thread is gone.
    pub fn start(&mut self, input: I) -> Result<(), I> {
        let Some(inputs) = &self.inputs else {
            return Err(input);
        };
        inputs.send(input).map_err(|e| e.0)?;
        self.pending += 1;
        Ok(())
    }

    /// Waits for the output of the oldest input not finished yet: `Err` with the panic's
    /// payload if the job panicked, `None` when nothing is pending or the thread is gone.
    pub fn finish(&mut self) -> Option<std::thread::Result<O>> {
        if self.pending == 0 {
            return None;
        }
        self.pending -= 1;
        self.outputs.recv().ok()
    }

    /// Stops the thread after its pending inputs and waits until it has exited
    /// (dropping does the same). Outputs not taken are dropped on this thread.
    pub fn stop(&mut self) {
        self.inputs = None;
        if let Some(thread) = self.thread.take() {
            // The job's panics are caught on the thread, so it cannot panic itself.
            let _ = thread.join();
        }
        while self.outputs.try_recv().is_ok() {}
        self.pending = 0;
    }
}

impl<I, O> Drop for Worker<I, O> {
    fn drop(&mut self) {
        self.inputs = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jobs_run_in_order_on_one_thread() {
        let mut worker =
            Worker::spawn("test worker", |n: u32| (n * 2, std::thread::current().id())).unwrap();
        let mut threads = Vec::new();
        for n in 0..50 {
            worker.start(n).unwrap();
            let (doubled, thread) = worker.finish().unwrap().unwrap();
            assert_eq!(doubled, n * 2);
            threads.push(thread);
        }
        assert_ne!(threads[0], std::thread::current().id());
        assert!(threads.iter().all(|t| *t == threads[0]), "one thread");
        assert!(worker.finish().is_none(), "nothing pending");
    }

    #[test]
    fn several_inputs_queue_up() {
        let mut worker = Worker::spawn("test worker", |n: u32| n + 1).unwrap();
        for n in 0..3 {
            worker.start(n).unwrap();
        }
        let outputs: Vec<u32> = (0..3).map(|_| worker.finish().unwrap().unwrap()).collect();
        assert_eq!(outputs, [1, 2, 3]);
    }

    #[test]
    fn a_panicking_job_reports_and_the_thread_goes_on() {
        let mut worker = Worker::spawn("test worker", |n: u32| {
            assert!(n != 1, "job one fails");
            n
        })
        .unwrap();
        worker.start(1).unwrap();
        let payload = worker.finish().unwrap().unwrap_err();
        let message = payload
            .downcast_ref::<&str>()
            .map(|m| (*m).to_owned())
            .or_else(|| payload.downcast_ref::<String>().cloned());
        assert_eq!(message.as_deref(), Some("job one fails"));
        worker.start(2).unwrap();
        assert_eq!(worker.finish().unwrap().unwrap(), 2);
    }

    #[test]
    fn stop_joins_the_thread_and_later_inputs_come_back() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        let exited = Arc::new(AtomicBool::new(false));
        struct SetOnDrop(Arc<AtomicBool>);
        impl Drop for SetOnDrop {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let guard = SetOnDrop(exited.clone());
        let mut worker = Worker::spawn("test worker", move |n: u32| {
            let _keep = &guard;
            n
        })
        .unwrap();
        worker.start(7).unwrap();
        worker.stop();
        // The job (and what it owns) is gone once `stop` returns: the thread exited.
        assert!(exited.load(Ordering::SeqCst));
        assert_eq!(worker.start(8), Err(8));
        assert!(worker.finish().is_none());
    }
}
