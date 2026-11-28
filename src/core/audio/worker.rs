//! One running audio job and one replaceable pending request per worker.
use parking_lot::{Condvar, Mutex};
use std::sync::Arc;

struct State<I, O> {
    generation: u64,
    pending: Option<I>,
    result: Option<O>,
    closed: bool,
}

pub(crate) struct LatestWorker<I, O> {
    shared: Arc<(Mutex<State<I, O>>, Condvar)>,
}

impl<I: Send + 'static, O: Send + 'static> LatestWorker<I, O> {
    pub(crate) fn new(run: impl Fn(I, &dyn Fn() -> bool) -> O + Send + 'static) -> Self {
        let shared = Arc::new((
            Mutex::new(State {
                generation: 0,
                pending: None,
                result: None,
                closed: false,
            }),
            Condvar::new(),
        ));
        let worker = Arc::clone(&shared);
        std::thread::spawn(move || loop {
            let (lock, wake) = &*worker;
            let (generation, input) = {
                let mut state = lock.lock();
                loop {
                    if state.closed {
                        return;
                    }
                    if let Some(input) = state.pending.take() {
                        break (state.generation, input);
                    }
                    wake.wait(&mut state);
                }
            };
            let output = run(input, &|| lock.lock().generation != generation);
            let mut state = lock.lock();
            if state.generation == generation {
                state.result = Some(output);
            }
        });
        Self { shared }
    }

    pub(crate) fn replace(&self, input: Option<I>) {
        let (lock, wake) = &*self.shared;
        let mut state = lock.lock();
        state.generation = state.generation.wrapping_add(1);
        state.pending = input;
        state.result = None;
        wake.notify_one();
    }

    pub(crate) fn take(&self) -> Option<O> {
        self.shared.0.lock().result.take()
    }
}

impl<I, O> Drop for LatestWorker<I, O> {
    fn drop(&mut self) {
        let (lock, wake) = &*self.shared;
        let mut state = lock.lock();
        state.generation = state.generation.wrapping_add(1);
        state.closed = true;
        wake.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    #[test]
    fn replaces_queued_work_and_discards_stale_results() {
        let (started, starts) = channel();
        let (resume, proceed) = channel();
        let worker = LatestWorker::new(move |input, cancelled| {
            started.send(input).unwrap();
            if input == 1 {
                proceed.recv().unwrap();
                assert!(cancelled());
            }
            input
        });
        worker.replace(Some(1));
        assert_eq!(starts.recv().unwrap(), 1);
        worker.replace(Some(2));
        worker.replace(Some(3));
        resume.send(()).unwrap();
        assert_eq!(starts.recv().unwrap(), 3);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if let Some(result) = worker.take() {
                assert_eq!(result, 3);
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
    }
}
