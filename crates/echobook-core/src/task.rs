//! Run a blocking job (a network request) on a background thread and pick up its result from
//! the UI thread without waiting. Core stays free of any UI toolkit: the caller passes a `wake`
//! function, which the UI uses to request a repaint.

use std::sync::mpsc::{Receiver, channel};

#[derive(Debug)]
pub struct Task<T> {
    rx: Receiver<T>,
}

impl<T: Send + 'static> Task<T> {
    pub fn spawn(
        wake: impl Fn() + Send + 'static,
        job: impl FnOnce() -> T + Send + 'static,
    ) -> Self {
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let _ = tx.send(job());
            wake();
        });
        Self { rx }
    }
}

impl<T> Task<T> {
    /// The result, once; `None` while the job is still running. A job that panicked reports
    /// nothing, ever, so callers should treat it as cancelled.
    pub fn poll(&mut self) -> Option<T> {
        self.rx.try_recv().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn result_arrives() {
        let (tx, rx) = channel();
        let mut task = Task::spawn(move || tx.send(()).unwrap(), || 41 + 1);
        rx.recv().unwrap();
        assert_eq!(task.poll(), Some(42));
        assert_eq!(task.poll(), None);
    }
}
