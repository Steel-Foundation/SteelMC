#![expect(
    clippy::disallowed_types,
    reason = "this module is the canonical definition of the allowed lock types"
)]
//! The lock types used across Steel.

use std::sync::Arc;

use tokio::sync::{Mutex, Notify, RwLock};

/// A synchronous mutex.
pub type SyncMutex<T> = parking_lot::Mutex<T>;
/// A synchronous read-write lock.
pub type SyncRwLock<T> = parking_lot::RwLock<T>;

/// An asynchronous mutex.
pub type AsyncMutex<T> = Mutex<T>;
/// An asynchronous read-write lock.
pub type AsyncRwLock<T> = RwLock<T>;

/// Condition-broadcast notification that registers before evaluating predicates,
/// preventing lost-wakeup bugs from raw `tokio::sync::Notify::notified()`.
#[derive(Debug, Default)]
pub struct AsyncNotify {
    inner: Notify,
}

impl AsyncNotify {
    /// Creates a new `AsyncNotify`.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            inner: Notify::const_new(),
        }
    }

    /// Wakes all currently registered waiters.
    pub fn notify_waiters(&self) {
        self.inner.notify_waiters();
    }

    /// Waits until `try_ready` returns `Some(value)`.
    ///
    /// Registers and enables the waiter before each predicate check so concurrent
    /// [`Self::notify_waiters`] calls can never be missed.
    pub async fn wait_until<T>(&self, mut try_ready: impl FnMut() -> Option<T>) -> T {
        loop {
            let notified = self.inner.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Some(value) = try_ready() {
                return value;
            }
            notified.await;
        }
    }

    /// Waits until `condition` returns `true`.
    ///
    /// Registers and enables the waiter before each predicate check so concurrent
    /// [`Self::notify_waiters`] calls can never be missed.
    pub async fn wait_for(&self, mut condition: impl FnMut() -> bool) {
        self.wait_until(|| condition().then_some(())).await;
    }

    /// Registers a waiter, evaluates `should_wait`, and awaits one notification if it returns `true`.
    pub async fn wait_once_if(&self, should_wait: impl FnOnce() -> bool) {
        let notified = self.inner.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if should_wait() {
            notified.await;
        }
    }
}

/// A value shared across threads behind the crate's standard lock.
pub type Shared<T> = Arc<SyncMutex<T>>;

/// Wraps `value` in the standard shared lock handle.
pub fn shared<T>(value: T) -> Shared<T> {
    Arc::new(SyncMutex::new(value))
}

/// Wraps this value in an `Arc<SyncMutex<>>`
pub trait IntoShared: Sized {
    /// Wraps this value in an `Arc<SyncMutex<>>`
    fn into_shared(self) -> Shared<Self> {
        Arc::new(SyncMutex::new(self))
    }
}

impl<T> IntoShared for T {}
