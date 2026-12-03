//! Plan inference over a bounded stream supplied by an authenticated adapter.
//! This layer carries text and cancellation receipts. It does not establish
//! peer identity or own the meeting process.

mod client;
mod frames;
#[cfg(target_os = "macos")]
mod macos_owner;
mod owner;
#[cfg(test)]
mod tests;

use super::DesktopChatGptSession;
use crate::session_wire::{read_frame, write_frame};
use frames::{Reply, RESPONSE_BYTES};
use std::io;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};

pub use client::PlanProxy;
#[cfg(target_os = "macos")]
#[doc(hidden)]
pub use macos_owner::run_inherited;
pub use owner::PlanAdmission;

const WRITE_TIMEOUT: Duration = Duration::from_secs(2);

/// Send Ready only after authenticating the exact relay client.
pub async fn write_ready(stream: &mut (impl AsyncWrite + Unpin)) -> io::Result<()> {
    write_frame(stream, &Reply::Ready, RESPONSE_BYTES).await
}

/// Call only on the stream attached to the authenticated relay owner.
pub async fn read_ready(stream: &mut (impl AsyncRead + Unpin)) -> io::Result<bool> {
    Ok(matches!(
        read_frame(stream, RESPONSE_BYTES).await?,
        Some(Reply::Ready)
    ))
}

/// Serve an already authenticated stream using the owner's exact bound plan.
pub async fn serve(
    pipe: impl AsyncRead + AsyncWrite + Unpin,
    admission: &Arc<PlanAdmission>,
    provider: &DesktopChatGptSession,
) -> anyhow::Result<()> {
    owner::serve(pipe, admission, provider).await
}
