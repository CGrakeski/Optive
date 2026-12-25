//! Blocking native work only. Jobs never receive a VM or GC-managed Values.
//! Language fibers retain their arguments and build Values on resumption.

use std::any::Any;
use std::collections::VecDeque;
use std::sync::{Arc, OnceLock, mpsc};

use parking_lot::Mutex;

use crate::{Result, RuntimeError};

type Job = Box<dyn FnOnce() + Send>;
type NativeResult = Result<Box<dyn Any + Send>>;

pub(crate) struct Pending {
    result: Mutex<Option<NativeResult>>,
}

impl Pending {
    pub(crate) fn take<T: Send + 'static>(&self) -> Option<Result<T>> {
        self.result.lock().take().map(|result| {
            result.and_then(|value| {
                value.downcast::<T>().map(|value| *value).map_err(|_| {
                    RuntimeError::msg("internal error: native wait result type mismatch")
                })
            })
        })
    }
}

/// Per-handle FIFO. Only its drain job enters the shared pool, so waiting for
/// the same handle never consumes additional native workers.
#[derive(Default)]
pub(crate) struct SerialQueue(Mutex<SerialState>);

#[derive(Default)]
struct SerialState {
    jobs: VecDeque<Job>,
    running: bool,
    closing: bool,
}

impl SerialQueue {
    pub(crate) fn is_closing(&self) -> bool {
        self.0.lock().closing
    }
    pub(crate) fn submit<T: Send + 'static>(
        self: &Arc<Self>,
        closing: bool,
        job: impl FnOnce() -> Result<T> + Send + 'static,
        wake: impl FnOnce() + Send + 'static,
    ) -> Result<Arc<Pending>> {
        let pending = Arc::new(Pending {
            result: Mutex::new(None),
        });
        let output = pending.clone();
        let mut state = self.0.lock();
        if state.closing && !closing {
            return Err(RuntimeError::io_err("native handle is closing or closed"));
        }
        if state.jobs.len() >= 256 {
            return Err(RuntimeError::io_err("native handle queue is full"));
        }
        // Reserve a drain before publishing a job; submission failure leaves
        // the handle open and never strands accepted operations.
        if !state.running {
            let queue = self.clone();
            pool()?
                .try_send(Box::new(move || {
                    loop {
                        let job = {
                            let mut state = queue.0.lock();
                            match state.jobs.pop_front() {
                                Some(job) => job,
                                None => {
                                    state.running = false;
                                    return;
                                }
                            }
                        };
                        job();
                    }
                }))
                .map_err(|e| RuntimeError::io_err(format!("cannot submit native I/O: {e}")))?;
            state.running = true;
        }
        state.closing |= closing;
        state.jobs.push_back(Box::new(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job))
                .unwrap_or_else(|_| Err(RuntimeError::io_err("native I/O worker panicked")))
                .map(|value| Box::new(value) as Box<dyn Any + Send>);
            *output.result.lock() = Some(result);
            wake();
        }));
        Ok(pending)
    }
}

fn pool() -> Result<&'static mpsc::SyncSender<Job>> {
    pool_for(false)
}

fn pool_for(server: bool) -> Result<&'static mpsc::SyncSender<Job>> {
    static POOL: OnceLock<std::result::Result<mpsc::SyncSender<Job>, String>> = OnceLock::new();
    static SERVER_POOL: OnceLock<std::result::Result<mpsc::SyncSender<Job>, String>> =
        OnceLock::new();
    let pool = if server { &SERVER_POOL } else { &POOL };
    pool.get_or_init(|| {
        let threads = std::env::var("OPTIVE_IO_THREADS")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(8)
            .clamp(1, 128);
        let (sender, receiver) = mpsc::sync_channel::<Job>(256);
        let receiver = Arc::new(Mutex::new(receiver));
        for index in 0..threads {
            let receiver = receiver.clone();
            std::thread::Builder::new()
                .name(format!(
                    "optive-{}-{index}",
                    if server { "http" } else { "io" }
                ))
                .spawn(move || {
                    loop {
                        let job = receiver.lock().recv();
                        match job {
                            Ok(job) => job(),
                            Err(_) => break,
                        }
                    }
                })
                .map_err(|error| format!("cannot start I/O worker: {error}"))?;
        }
        Ok(sender)
    })
    .as_ref()
    .map_err(|error| RuntimeError::io_err(error.clone()))
}

pub(crate) fn submit<T: Send + 'static>(
    job: impl FnOnce() -> Result<T> + Send + 'static,
    wake: impl FnOnce() + Send + 'static,
) -> Result<Arc<Pending>> {
    submit_to(false, job, wake)
}

/// Separate bounded server transport pool prevents local HTTP clients occupying
/// every generic I/O worker while their server's reads wait in the same queue.
pub(crate) fn submit_http<T: Send + 'static>(
    job: impl FnOnce() -> Result<T> + Send + 'static,
    wake: impl FnOnce() + Send + 'static,
) -> Result<Arc<Pending>> {
    submit_to(true, job, wake)
}

fn submit_to<T: Send + 'static>(
    server: bool,
    job: impl FnOnce() -> Result<T> + Send + 'static,
    wake: impl FnOnce() + Send + 'static,
) -> Result<Arc<Pending>> {
    let pending = Arc::new(Pending {
        result: Mutex::new(None),
    });
    let output = pending.clone();
    pool_for(server)?
        .try_send(Box::new(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job))
                .unwrap_or_else(|_| Err(RuntimeError::io_err("native I/O worker panicked")))
                .map(|value| Box::new(value) as Box<dyn Any + Send>);
            *output.result.lock() = Some(result);
            wake();
        }))
        .map_err(|error| RuntimeError::io_err(format!("cannot submit native I/O: {error}")))?;
    Ok(pending)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn serial_queue_is_bounded_fifo_and_close_rejects_new_work() {
        let queue = Arc::new(SerialQueue::default());
        let (started, start) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        queue
            .submit(
                false,
                move || {
                    started.send(()).unwrap();
                    gate.recv().unwrap();
                    Ok(())
                },
                || {},
            )
            .unwrap();
        start.recv_timeout(Duration::from_secs(5)).unwrap();
        let order = Arc::new(Mutex::new(Vec::new()));
        let (all_done, all_completed) = mpsc::channel();
        for index in 0..256 {
            let order = order.clone();
            let all_done = all_done.clone();
            queue
                .submit(
                    false,
                    move || {
                        order.lock().push(index);
                        Ok(())
                    },
                    move || {
                        if index == 255 {
                            let _ = all_done.send(());
                        }
                    },
                )
                .unwrap();
        }
        assert!(queue.submit(false, || Ok(()), || {}).is_err());
        release.send(()).unwrap();
        let (done, completed) = mpsc::channel();
        // Wait for all accepted jobs using their ordered completion signal.
        all_completed.recv_timeout(Duration::from_secs(5)).unwrap();
        queue
            .submit(
                true,
                || Ok(()),
                move || {
                    done.send(()).unwrap();
                },
            )
            .unwrap();
        completed.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(*order.lock(), (0..256).collect::<Vec<_>>());
        assert!(queue.submit(false, || Ok(()), || {}).is_err());
        assert!(queue.submit(true, || Ok(()), || {}).is_ok());
    }
}
