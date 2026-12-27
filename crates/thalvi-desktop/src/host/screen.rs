//! Forward desktop lock events without manufacturing an unlock when the listener fails.

use std::rc::Rc;

use super::{Desktop, HostError};

/// Follows the desktop on its own thread. A missing signal leaves the last known state in force.
///
/// # Errors
/// Returns the operating system error if the thread cannot start.
pub fn follow_screen(on_change: impl Fn(bool) + Send + 'static) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("thalvi-screen".to_owned())
        .spawn(move || {
            let notify: Rc<dyn Fn(bool)> = Rc::new(on_change);
            listen(&notify, Desktop::watch_screen_lock);
        })
        .map(drop)
}

fn listen(on_change: &Rc<dyn Fn(bool)>, watch: impl FnOnce(&Rc<dyn Fn(bool)>) -> HostError) {
    let error = watch(on_change);
    tracing::warn!(
        "Screen lock monitoring stopped. Keeping the last known state until restart: {error}"
    );
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    #[test]
    fn losing_the_listener_never_unlocks_a_locked_screen() {
        let locked = Rc::new(Cell::new(false));
        let state = Rc::clone(&locked);
        let notify: Rc<dyn Fn(bool)> = Rc::new(move |now| state.set(now));
        listen(&notify, |notify| {
            notify(true);
            HostError::Unsupported("session bus closed".to_owned())
        });
        assert!(locked.get());
    }
}
