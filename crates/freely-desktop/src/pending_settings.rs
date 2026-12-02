//! Tracks durable Desktop writes that can outlive their UI or meeting.

use std::future::Future;
use tokio::sync::watch;
use tokio::task::JoinHandle;

#[derive(Clone)]
pub struct PendingSettingsWork(watch::Sender<usize>);

impl Default for PendingSettingsWork {
    fn default() -> Self {
        Self(watch::channel(0).0)
    }
}

pub struct SettingsWorkLease(watch::Sender<usize>);

impl PendingSettingsWork {
    pub fn is_idle(&self) -> bool {
        *self.0.borrow() == 0
    }

    pub fn track(&self) -> SettingsWorkLease {
        self.0.send_modify(|pending| *pending += 1);
        SettingsWorkLease(self.0.clone())
    }

    /// Acquire the lease before scheduling work that may outlive its waiter.
    pub fn spawn<T: Send + 'static>(
        &self,
        operation: impl Future<Output = T> + Send + 'static,
    ) -> JoinHandle<T> {
        let lease = self.track();
        tokio::spawn(async move {
            let _lease = lease;
            operation.await
        })
    }

    pub async fn settle(&self) {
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
    use tokio::sync::oneshot;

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

    #[tokio::test]
    async fn cancelled_startup_waiter_leaves_durable_work_tracked() {
        let work = PendingSettingsWork::default();
        let (started, ready) = oneshot::channel();
        let (finish, complete) = oneshot::channel();
        let (committed, receipt) = oneshot::channel();
        let startup = work.spawn(async move {
            started.send(()).unwrap();
            complete.await.unwrap();
            committed.send(()).unwrap();
        });
        assert!(!work.is_idle());
        ready.await.unwrap();
        drop(startup);
        let mut settled = std::pin::pin!(work.settle());
        assert!(tokio::time::timeout(Duration::ZERO, &mut settled)
            .await
            .is_err());
        finish.send(()).unwrap();
        receipt.await.unwrap();
        settled.await;
        assert!(work.is_idle());
    }
}
