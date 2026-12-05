use super::*;

/// Unix seconds — for transcript timestamps and the coddy session nonce.
pub(super) fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Keep only id-safe characters (coddy/codex ids must be shell- and FS-safe).
fn sanitize_id(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect()
}

/// A fresh coddy session id, unique per (run,node,attempt). Steer reuses the id
/// already stored on the node; only a first-run/rerun mints a new one (new nonce
/// → a fresh coddy session, which is what a from-scratch rerun must be).
pub(super) fn new_coddy_session_id(run_id: &str, node: &str) -> String {
    format!(
        "sess_{}_{}",
        sanitize_id(&format!("{run_id}-{node}")),
        artifacts::next_millis()
    )
}

/// An operator stop flag (D12): cheap to clone — every clone shares the same
/// flag — both pollable (`is_fired`) and awaitable (`fired`). A `fire` is
/// one-shot: the owner re-arms by installing a fresh flag on the next
/// admission, never by un-firing this one.
#[derive(Clone, Default)]
pub(crate) struct StopFlag {
    fired: Arc<StdMutex<bool>>,
    wake: Arc<tokio::sync::Notify>,
}

impl StopFlag {
    pub(crate) fn fire(&self) {
        let mut fired = self.fired.lock().expect("stop flag");
        if !*fired {
            *fired = true;
            self.wake.notify_waiters();
        }
    }

    pub(crate) fn is_fired(&self) -> bool {
        *self.fired.lock().expect("stop flag")
    }

    /// Resolves once the flag fires — immediately if it already has. The
    /// waiter is registered BEFORE the predicate is checked, so a fire
    /// between the check and the await can never be lost (the same dance the
    /// parked `wait_for_answers` loop does with the answers `Notify`).
    pub(crate) async fn fired(&self) {
        if self.is_fired() {
            return;
        }
        let notified = self.wake.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if self.is_fired() {
            return;
        }
        notified.await;
    }
}

/// The stop channels one attempt answers to: its own node's flag plus the
/// run-stop epoch it was admitted under. A run-level stop fires every live
/// node flag AND bumps the epoch, so `fired()` only needs to listen on the
/// node and shutdown flags. The epoch check also denies an admission made
/// with a run-stop already pending.
#[derive(Clone, Default)]
pub(crate) struct StopSet {
    pub(crate) node: StopFlag,
    pub(crate) epoch: u64,
    pub(crate) stop_epoch: Arc<std::sync::atomic::AtomicU64>,
    /// Set when the owning run is shutting down with its supervisor. The
    /// attempt still stops through the same node flag, but the cause is not
    /// the operator's per-run stop and must be accounted honestly.
    pub(crate) shutdown: StopFlag,
}

impl StopSet {
    pub(crate) fn is_fired(&self) -> bool {
        self.is_shutdown()
            || self.node.is_fired()
            || self.stop_epoch.load(Ordering::SeqCst) != self.epoch
    }

    pub(crate) fn is_shutdown(&self) -> bool {
        self.shutdown.is_fired()
    }

    /// Admission can precede prompt rendering and artifact I/O. Serialize the
    /// actual spawn against shutdown so a prepared command cannot start late.
    pub(super) fn spawn(
        &self,
        cmd: &mut Command,
    ) -> std::io::Result<Option<tokio::process::Child>> {
        let shutdown = self.shutdown.fired.lock().expect("shutdown flag");
        if *shutdown || self.node.is_fired() || self.stop_epoch.load(Ordering::SeqCst) != self.epoch
        {
            return Ok(None);
        }
        cmd.spawn().map(Some)
    }

    pub(crate) async fn fired(&self) {
        tokio::select! {
            _ = self.shutdown.fired() => {},
            _ = self.node.fired() => {},
        }
    }
}
