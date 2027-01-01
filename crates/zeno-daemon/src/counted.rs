//! A lock that counts how often what it holds may have changed, so that whoever keeps a copy of it
//! can tell, without waiting for the lock, whether the copy is still right.

use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use zeno_core::diagnostics::poison;

#[derive(Debug, Default)]
pub(crate) struct Counted<T> {
    held: Mutex<T>,
    changes: AtomicU64,
}

impl<T> Counted<T> {
    pub(crate) fn new(held: T) -> Counted<T> {
        Counted { held: Mutex::new(held), changes: AtomicU64::new(0) }
    }

    /// `what` names the lock, as `poison::lock` reports it.
    pub(crate) fn lock(&self, what: &str) -> Counting<'_, T> {
        Counting { guard: poison::lock(&self.held, what), changes: &self.changes }
    }

    #[cfg(test)]
    pub(crate) fn is_locked(&self) -> bool {
        self.held.try_lock().is_err()
    }

    /// How often a holder has reached for what is held in order to change it. A copy made under
    /// the lock is right for as long as this says what [`Counting::changes`] said then.
    pub(crate) fn changes(&self) -> u64 {
        self.changes.load(Ordering::Acquire)
    }
}

/// What a [`Counted`] lock holds, while it is locked. Every mutable use counts as a change, since
/// nothing here can tell whether it made one.
#[derive(Debug)]
pub(crate) struct Counting<'a, T> {
    guard: MutexGuard<'a, T>,
    changes: &'a AtomicU64,
}

impl<T> Counting<'_, T> {
    pub(crate) fn changes(&self) -> u64 {
        self.changes.load(Ordering::Acquire)
    }

    /// A mutable use that changes nothing anyone copies, and so is not counted.
    pub(crate) fn uncounted(&mut self) -> &mut T {
        &mut self.guard
    }
}

impl<T> Deref for Counting<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.guard
    }
}

impl<T> DerefMut for Counting<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        self.changes.fetch_add(1, Ordering::Release);
        &mut self.guard
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_is_counted_before_the_lock_is_let_go_and_a_read_is_not() {
        let counted = Counted::new(vec![1]);
        let before = counted.changes();
        assert_eq!(counted.lock("test").len(), 1);
        assert_eq!(counted.changes(), before);

        let mut held = counted.lock("test");
        held.push(2);
        assert_ne!(counted.changes(), before);
        assert_eq!(counted.changes(), held.changes());
        let changed = held.changes();
        held.uncounted().clear();
        assert_eq!(held.changes(), changed);
    }
}
