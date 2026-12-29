use std::{
    sync::{Condvar, Mutex},
    time::{Duration, Instant},
};

use crate::handle::lock;

/// Lets `SQLCancel` wake up a sleeping statement from another thread.
#[derive(Default)]
pub struct Interruption {
    state: Mutex<Execution>,
    changed: Condvar,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Execution {
    #[default]
    Idle,
    Sleeping,
    Cancelled,
}

impl Interruption {
    /// Returns whether the whole time passed.
    pub fn sleep(&self, duration: Duration) -> bool {
        let deadline = Instant::now() + duration;
        let mut state = lock(&self.state);
        *state = Execution::Sleeping;
        while *state == Execution::Sleeping {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            state = self
                .changed
                .wait_timeout(state, remaining)
                .map_or_else(|error| error.into_inner().0, |(state, _)| state);
        }
        std::mem::take(&mut *state) != Execution::Cancelled
    }

    pub fn cancel(&self) -> bool {
        let mut state = lock(&self.state);
        let sleeping = *state == Execution::Sleeping;
        if sleeping {
            *state = Execution::Cancelled;
            self.changed.notify_all();
        }
        sleeping
    }
}
