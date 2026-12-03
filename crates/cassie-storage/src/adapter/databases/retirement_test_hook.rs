use std::cell::RefCell;

use super::Midge;

type Observer = Box<dyn FnOnce()>;

thread_local! {
    static NEXT_RETIREMENT: RefCell<Option<Observer>> = const { RefCell::new(None) };
}

pub(super) fn observe_retirement() {
    if let Some(observer) = NEXT_RETIREMENT.with(RefCell::take) {
        observer();
    }
}

impl Midge {
    #[doc(hidden)]
    pub fn observe_next_database_retirement_for_test(
        observer: impl FnOnce() + 'static,
    ) -> impl Drop {
        struct Restore(Option<Observer>);

        impl Drop for Restore {
            fn drop(&mut self) {
                drop(NEXT_RETIREMENT.with(|slot| slot.replace(self.0.take())));
            }
        }

        Restore(NEXT_RETIREMENT.with(|slot| slot.replace(Some(Box::new(observer)))))
    }
}
