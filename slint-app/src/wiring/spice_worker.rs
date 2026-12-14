//! Both update paths must release their busy state even on a worker failure.
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Mutex};

fn run<T>(task: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    catch_unwind(AssertUnwindSafe(task))
        .unwrap_or_else(|_| Err("The spice2x update stopped unexpectedly. Please retry.".into()))
}

pub(super) fn spawn<T: Send + 'static>(
    task: impl FnOnce() -> Result<T, String> + Send + 'static,
    done: impl FnOnce(Result<T, String>) + Send + 'static,
) {
    // Keep ownership of the UI callback until we know the worker started.
    let callback = Arc::new(Mutex::new(Some(done)));
    let worker = callback.clone();
    let result = std::thread::Builder::new()
        .name("spice-update".into())
        .spawn(move || {
            let result = run(task);
            let done = worker
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            if let Some(done) = done {
                let _ = slint::invoke_from_event_loop(move || done(result));
            }
        });
    if let Err(e) = result {
        let done = callback
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(done) = done {
            done(Err(format!("Couldn’t start the spice2x update. {e}")));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interrupted_jobs_are_errors_and_normal_results_survive() {
        assert!(run::<()>(|| panic!("simulated interruption"))
            .unwrap_err()
            .contains("retry"));
        assert_eq!(run(|| Ok(42)), Ok(42));
        assert_eq!(
            run::<()>(|| Err("cancelled".into())),
            Err("cancelled".into())
        );
    }
}
