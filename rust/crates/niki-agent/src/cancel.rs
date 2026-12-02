use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tokio::sync::watch;

/// Stops a running turn at the next checkpoint.
///
/// A UI thread cancels the handle; the turn loop watches it while it waits on a
/// provider stream or a running tool, so a silent provider or a blocked command
/// cannot delay the stop. The transcript it already produced is kept and the
/// turn returns with a cancelled stop reason (RULES.md 6).
#[derive(Debug, Clone, Default)]
pub struct CancelHandle {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    flag: AtomicBool,
    wake: watch::Sender<bool>,
}

impl Default for Inner {
    fn default() -> Self {
        let (wake, _) = watch::channel(false);
        Self {
            flag: AtomicBool::new(false),
            wake,
        }
    }
}

impl CancelHandle {
    /// A handle that is not cancelled.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Ask the turn to stop.
    pub fn cancel(&self) {
        self.inner.flag.store(true, Ordering::SeqCst);
        self.inner.wake.send_replace(true);
    }

    /// Whether a cancel has been requested.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.inner.flag.load(Ordering::SeqCst)
    }

    /// Wait until a cancel is requested, without polling.
    ///
    /// Returns at once when the flag is already set. A `watch` channel is used
    /// rather than a notification so a cancel that lands between the flag check
    /// and the first poll is not lost.
    pub async fn cancelled(&self) {
        let mut wake = self.inner.wake.subscribe();
        if *wake.borrow_and_update() {
            return;
        }
        while wake.changed().await.is_ok() {
            if *wake.borrow_and_update() {
                return;
            }
        }
        // Every sender is gone, so no further cancel can arrive.
        std::future::pending::<()>().await;
    }

    /// Clear the flag, so one handle serves every turn of a session.
    ///
    /// A full-screen app keeps one handle for the whole session and cancels the
    /// turn that is running; the worker clears it before the next turn starts.
    pub fn reset(&self) {
        self.inner.flag.store(false, Ordering::SeqCst);
        self.inner.wake.send_replace(false);
    }
}
