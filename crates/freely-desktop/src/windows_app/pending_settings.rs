//! Tasks that own durable Desktop writes independently of their GPUI editor.

use tokio::sync::watch;

#[derive(Clone)]
pub(super) struct PendingSettingsWork(watch::Sender<usize>);

impl Default for PendingSettingsWork {
    fn default() -> Self {
        Self(watch::channel(0).0)
    }
}

pub(super) struct SettingsWorkLease(watch::Sender<usize>);

impl PendingSettingsWork {
    pub(super) fn is_idle(&self) -> bool {
        *self.0.borrow() == 0
    }

    pub(super) fn track(&self) -> SettingsWorkLease {
        self.0.send_modify(|pending| *pending += 1);
        SettingsWorkLease(self.0.clone())
    }

    pub(super) async fn settle(&self) {
        let mut pending = self.0.subscribe();
        let _ = pending.wait_for(|pending| *pending == 0).await;
    }
}

impl Drop for SettingsWorkLease {
    fn drop(&mut self) {
        self.0.send_modify(|pending| *pending -= 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn retirement_waits_for_all_task_leases() {
        let writes = PendingSettingsWork::default();
        let first = writes.track();
        let second = writes.track();
        let mut settled = std::pin::pin!(writes.settle());
        drop(first);
        assert!(tokio::time::timeout(Duration::ZERO, &mut settled)
            .await
            .is_err());
        drop(second);
        settled.await;
    }
}
