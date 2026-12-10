//! Scoped observation of the real document staging attempt and native wait.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use crate::adapter::NativePublicationControlScope;

#[doc(hidden)]
pub enum Boundary {
    Attempt,
    AfterWait {
        deadline: Option<Instant>,
        timeout: Duration,
    },
}

type Observer = Box<dyn FnMut(Boundary)>;

thread_local! {
    static OBSERVER: RefCell<Option<Observer>> = RefCell::new(None);
}

#[doc(hidden)]
pub struct Guard;

impl Drop for Guard {
    fn drop(&mut self) {
        OBSERVER.with(|slot| slot.replace(None));
    }
}

/// # Panics
/// Panics when the current thread already has an observer.
#[doc(hidden)]
#[must_use]
pub fn observe(observer: impl FnMut(Boundary) + 'static) -> Guard {
    OBSERVER.with(|slot| {
        assert!(slot.replace(Some(Box::new(observer))).is_none());
    });
    Guard
}

pub(super) fn attempt() {
    notify(|| Boundary::Attempt);
}

pub(super) fn after_wait(timeout: Duration) {
    notify(|| Boundary::AfterWait {
        deadline: NativePublicationControlScope::current_request_controls()
            .and_then(|controls| controls.context().deadline()),
        timeout,
    });
}

fn notify(boundary: impl FnOnce() -> Boundary) {
    OBSERVER.with(|slot| {
        if let Some(observer) = slot.borrow_mut().as_mut() {
            observer(boundary());
        }
    });
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::super::copy_retry::wait_budget_at;

    #[test]
    fn should_limit_a_copy_retry_wait_to_its_absolute_deadline() {
        // Arrange
        let now = Instant::now();
        let wait = Duration::from_millis(100);
        let early = Duration::from_millis(7);
        let late = Duration::from_millis(200);

        // Act
        let allowed = [Some(now + early), Some(now + late), Some(now), None]
            .map(|deadline| wait_budget_at(wait, deadline, now));

        // Assert
        assert_eq!(allowed, [early, wait, Duration::ZERO, wait]);
    }
}
