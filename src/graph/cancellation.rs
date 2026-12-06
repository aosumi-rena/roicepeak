use crate::{Result, invalid};
use std::{
    cell::RefCell,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

thread_local! {
    static GENERATIONS: RefCell<Vec<(Arc<AtomicU64>, u64)>> = const { RefCell::new(Vec::new()) };
}

pub fn with_cancellation<T>(current: Arc<AtomicU64>, expected: u64, run: impl FnOnce() -> T) -> T {
    struct Scope;
    impl Drop for Scope {
        fn drop(&mut self) {
            GENERATIONS.with_borrow_mut(|stack| stack.pop());
        }
    }

    GENERATIONS.with_borrow_mut(|stack| stack.push((current, expected)));
    let _scope = Scope;
    run()
}

pub(super) fn check() -> Result<()> {
    GENERATIONS.with_borrow(|stack| {
        if stack
            .iter()
            .any(|(current, expected)| current.load(Ordering::Acquire) != *expected)
        {
            return Err(invalid("Synthesis cancelled"));
        }
        Ok(())
    })
}
