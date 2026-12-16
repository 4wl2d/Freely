//! One-shot checks shared by the provider editors and the update menu.
//!
//! GPUI owns the UI thread. Each check gets a short-lived Tokio runtime on a
//! worker thread. Dropping the sender cancels the work. The editor still checks
//! its revision because a completion may already be queued when it closes.
use crate::Message;
use std::{future::Future, io};
use tokio::sync::{mpsc::UnboundedSender, oneshot};

pub(crate) fn spawn<F, T>(
    name: &str,
    send: UnboundedSender<Message>,
    operation: impl FnOnce() -> F + Send + 'static,
    runtime_error: T,
    complete: impl FnOnce(T) -> Message + Send + 'static,
) -> io::Result<oneshot::Sender<()>>
where
    F: Future<Output = T>,
    T: Send + 'static,
{
    let (cancel, cancelled) = oneshot::channel();
    std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let outcome = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime.block_on(async move {
                    tokio::select! {
                        biased;
                        _ = cancelled => None,
                        result = async { operation().await } => Some(result),
                    }
                }),
                Err(_) => Some(runtime_error),
            };
            if let Some(outcome) = outcome {
                let _ = send.send(complete(outcome));
            }
        })?;
    Ok(cancel)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::sync::mpsc;

    #[tokio::test]
    async fn dropping_owner_stops_the_worker_without_a_completion() {
        let (send, mut messages) = mpsc::unbounded_channel();
        let (started, ready) = oneshot::channel();
        let cancel = spawn(
            "panel-test-cancel",
            send,
            move || async move {
                let _ = started.send(());
                std::future::pending::<()>().await
            },
            (),
            |_| Message::ProbeFinished,
        )
        .unwrap();
        tokio::time::timeout(Duration::from_secs(5), ready)
            .await
            .unwrap()
            .unwrap();
        drop(cancel);
        assert!(
            tokio::time::timeout(Duration::from_secs(5), messages.recv())
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn completion_carries_the_original_request_id() {
        let (send, mut messages) = mpsc::unbounded_channel();
        let _owner = spawn(
            "panel-test-complete",
            send,
            || async { 42 },
            0,
            |id| Message::UpdateChecked(id, None),
        )
        .unwrap();
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(5), messages.recv())
                .await
                .unwrap(),
            Some(Message::UpdateChecked(42, None))
        ));
        assert!(messages.recv().await.is_none());
    }
}
