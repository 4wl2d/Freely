//! Private, versioned frames shared by the resident owner and panel.
//! A command carries its original monotonic deadline across process and
//! thread boundaries. Never turn an expired request into a fresh one.
use crate::windows_app::display_share_control::{
    Command, ControlFailure, ControlRequest, HiddenIdleStatus, Reply, MAX_REPLY_BYTES,
};
use crate::windows_app::panel_host::expect_frame;
use anyhow::{ensure, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;

pub(super) const BOOT: [u8; 5] = *b"FPB\x02B";
pub(super) const RUN: [u8; 5] = *b"FPB\x01G";
pub(super) const RECONNECT: [u8; 5] = *b"FPB\x01C";
const RETIREMENT: [u8; 5] = *b"FPB\x02T";
const RETIREMENT_ACK: [u8; 5] = *b"FPB\x01A";

async fn read_payload<T: DeserializeOwned>(pipe: &mut (impl AsyncRead + Unpin)) -> Result<T> {
    let length = usize::from(pipe.read_u16_le().await?);
    ensure!(
        (1..=MAX_REPLY_BYTES).contains(&length),
        "invalid resident panel message size"
    );
    let mut bytes = [0; MAX_REPLY_BYTES];
    pipe.read_exact(&mut bytes[..length]).await?;
    Ok(serde_json::from_slice(&bytes[..length])?)
}

async fn write_payload(pipe: &mut (impl AsyncWrite + Unpin), value: &impl Serialize) -> Result<()> {
    let bytes = serde_json::to_vec(value)?;
    ensure!(
        bytes.len() <= MAX_REPLY_BYTES,
        "resident panel message is too large"
    );
    pipe.write_u16_le(u16::try_from(bytes.len())?).await?;
    pipe.write_all(&bytes).await?;
    Ok(())
}

pub(super) fn retirement_pipe_name(panel_pipe: &str) -> String {
    format!("{panel_pipe}.retirement")
}

/// Kept only on the authenticated owner/child pipe. The public display
/// sharing status and the on-disk profile have no capture preference.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::windows_app) struct Retirement {
    pub proof: HiddenIdleStatus,
    pub capture_privacy: bool,
}

pub(super) async fn receive_retirement(
    pipe: &mut (impl AsyncRead + AsyncWrite + Unpin),
    panel_pid: u32,
    saved: oneshot::Sender<Retirement>,
) -> Result<()> {
    expect_frame(pipe, RETIREMENT).await?;
    let retirement: Retirement = read_payload(pipe).await?;
    let proof = retirement.proof;
    ensure!(
        proof.owner_pid == panel_pid
            && proof.hide_generation > 0
            && proof.verified_at_ns.is_some_and(|timestamp| timestamp > 0),
        "invalid resident retirement receipt"
    );
    saved
        .send(retirement)
        .map_err(|_| anyhow::anyhow!("resident owner stopped before saving retirement"))?;
    pipe.write_all(&RETIREMENT_ACK).await?;
    Ok(())
}

pub(super) async fn send_retirement(
    pipe: &mut (impl AsyncRead + AsyncWrite + Unpin),
    retirement: Retirement,
) -> Result<()> {
    pipe.write_all(&RETIREMENT).await?;
    write_payload(pipe, &retirement).await?;
    expect_frame(pipe, RETIREMENT_ACK).await
}

pub(super) async fn exchange(
    pipe: &mut (impl AsyncRead + AsyncWrite + Unpin),
    command: Command,
    deadline: u64,
) -> Result<Reply> {
    pipe.write_all(&command.frame()).await?;
    pipe.write_u64_le(deadline).await?;
    read_payload(pipe).await
}

pub(super) async fn serve_panel_commands(
    pipe: &mut (impl AsyncRead + AsyncWrite + Unpin),
    commands: &mpsc::Sender<ControlRequest>,
    clock_ns: fn() -> Option<u64>,
) -> Result<()> {
    loop {
        let mut frame = [0; 5];
        tokio::select! {
            _ = commands.closed() => return Ok(()),
            result = pipe.read_exact(&mut frame) => result?,
        };
        let command = Command::from_frame(frame)?;
        let deadline_ns = pipe.read_u64_le().await?;
        let mut unexpected = [0];
        let reply = tokio::select! {
            _ = pipe.read(&mut unexpected) => anyhow::bail!("private resident owner link closed"),
            reply = dispatch(commands, command, deadline_ns, clock_ns()) => reply,
        };
        write_payload(pipe, &reply).await?;
    }
}

// Both the owner relay and the GPUI queue are bounded. A slow consumer must
// not hold up later privacy requests past the caller's remaining budget.
pub(super) async fn dispatch(
    commands: &mpsc::Sender<ControlRequest>,
    command: Command,
    deadline_ns: u64,
    now: Option<u64>,
) -> Reply {
    let Some(now) = now.filter(|now| *now < deadline_ns) else {
        return Err(ControlFailure::Unavailable);
    };
    let (reply, response) = oneshot::channel();
    match commands.try_send(ControlRequest {
        command,
        reply,
        deadline_ns: Some(deadline_ns),
    }) {
        Ok(()) => match timeout(Duration::from_nanos(deadline_ns - now), response).await {
            Ok(Ok(reply)) => reply,
            _ => Err(ControlFailure::Unavailable),
        },
        Err(mpsc::error::TrySendError::Full(_)) => Err(ControlFailure::Busy),
        Err(mpsc::error::TrySendError::Closed(_)) => Err(ControlFailure::Unavailable),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::duplex;

    #[tokio::test]
    async fn panel_waits_for_owner_to_store_the_original_retirement_proof() {
        let (mut owner, mut panel) = duplex(512);
        let (saved, mut proof_in_owner) = oneshot::channel();
        let original = HiddenIdleStatus {
            owner_pid: 123,
            capture_end_tick: Some(7_000),
            hide_generation: 2,
            verified_at_ns: Some(8_000_000_000),
        };
        let receipt = Retirement {
            proof: original,
            capture_privacy: true,
        };
        let receive = receive_retirement(&mut owner, original.owner_pid, saved);
        let retire = async {
            send_retirement(&mut panel, receipt).await.unwrap();
            assert_eq!(proof_in_owner.try_recv().unwrap(), receipt);
        };
        let (received, ()) = tokio::join!(receive, retire);
        received.unwrap();
    }

    #[tokio::test]
    async fn owner_does_not_acknowledge_missing_native_timestamp_or_wrong_panel() {
        let original = HiddenIdleStatus {
            owner_pid: 123,
            capture_end_tick: None,
            hide_generation: 1,
            verified_at_ns: Some(5_000),
        };
        for proof in [
            HiddenIdleStatus {
                verified_at_ns: None,
                ..original
            },
            HiddenIdleStatus {
                owner_pid: 321,
                ..original
            },
        ] {
            let (mut owner, mut panel) = duplex(512);
            let (saved, proof_in_owner) = oneshot::channel();
            let receive =
                async move { receive_retirement(&mut owner, original.owner_pid, saved).await };
            let receipt = Retirement {
                proof,
                capture_privacy: false,
            };
            let (received, sent) = tokio::join!(receive, send_retirement(&mut panel, receipt));
            assert!(received.is_err());
            assert!(sent.is_err());
            assert!(proof_in_owner.await.is_err());
        }
    }
    #[tokio::test]
    async fn a_delayed_window_does_not_block_the_next_framed_command() {
        const NOW: u64 = 10_000;
        let (mut host, mut panel) = duplex(1024);
        let (commands, mut window) = mpsc::channel(1);
        let panel = serve_panel_commands(&mut panel, &commands, || Some(NOW));
        let host = async {
            let first = exchange(&mut host, Command::Show, NOW + 1).await.unwrap();
            assert_eq!(first, Err(ControlFailure::Unavailable));
            let next = exchange(&mut host, Command::Status, NOW + 1_000_000_000)
                .await
                .unwrap();
            assert_eq!(next, Err(ControlFailure::Rejected));
            drop(host);
        };
        let window = async {
            let delayed = window.recv().await.unwrap();
            assert_eq!(delayed.command, Command::Show);
            let next = window.recv().await.unwrap();
            assert!(delayed.reply.is_closed());
            assert_eq!(next.command, Command::Status);
            next.reply.send(Err(ControlFailure::Rejected)).unwrap();
        };
        let _ = tokio::join!(panel, host, window);
    }

    #[tokio::test]
    async fn a_missing_or_expired_clock_never_enqueues_a_command() {
        let (commands, mut requests) = mpsc::channel(1);
        for now in [None, Some(7), Some(8)] {
            assert_eq!(
                dispatch(&commands, Command::Show, 7, now).await,
                Err(ControlFailure::Unavailable)
            );
            assert!(matches!(
                requests.try_recv(),
                Err(mpsc::error::TryRecvError::Empty)
            ));
        }
    }

    #[tokio::test]
    async fn invalid_lengths_are_rejected_before_reading_a_payload() {
        for length in [0, u16::try_from(MAX_REPLY_BYTES + 1).unwrap()] {
            let mut wire = &length.to_le_bytes()[..];
            let error = read_payload::<Reply>(&mut wire).await.unwrap_err();
            assert_eq!(error.to_string(), "invalid resident panel message size");
        }
    }
}
