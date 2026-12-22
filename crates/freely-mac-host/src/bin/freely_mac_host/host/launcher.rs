//! The listener reads one bounded request per private client connection.
//! Only the main loop applies it and publishes a consistent status snapshot.

use super::{DisplayShare, Event, EventSender, Host};
use freely_mac_host::local::{HostStatus, Request, DISPLAY_SHARE_TIMEOUT};
use freely_mac_host::protocol::{read_message, write_message, TranscriptDetail};
use std::io::{self, BufReader};
use std::os::unix::net::{UnixListener, UnixStream};
use std::time::{Duration, Instant};

pub(super) fn serve(listener: UnixListener, events: EventSender) {
    for stream in listener.incoming() {
        if let Err(error) = stream.and_then(|stream| serve_one(stream, &events)) {
            if !matches!(
                error.kind(),
                io::ErrorKind::BrokenPipe | io::ErrorKind::WouldBlock
            ) {
                eprintln!("Freely launcher IPC: {error}");
            }
        }
    }
}

fn serve_one(stream: UnixStream, events: &EventSender) -> io::Result<()> {
    // The enclosing directory and listener are private to this uid.
    stream.set_read_timeout(Some(Duration::from_millis(500)))?;
    stream.set_write_timeout(Some(Duration::from_secs(1)))?;
    let Some(request) = read_message(&mut BufReader::new(&stream))? else {
        return Ok(());
    };
    events
        .send(Event::Request(request, stream))
        .map_err(|_| io::Error::other("Freely host event loop closed"))?;
    Ok(())
}

impl Host {
    pub(super) fn launcher_request(
        &mut self,
        request: Request,
        mut reply: UnixStream,
    ) -> io::Result<()> {
        let begin = matches!(request, Request::BeginDisplayShare);
        self.reap()?;
        self.request(request);
        self.reconcile()?;
        let status = self.status();
        if begin && status.display_share.active && !status.display_share.ready {
            self.share_replies
                .push((Instant::now() + DISPLAY_SHARE_TIMEOUT, reply));
        } else {
            let _ = write_message(&mut reply, &status);
        }
        Ok(())
    }

    fn request(&mut self, request: Request) {
        if self.quitting {
            return;
        }
        match request {
            Request::Status => {}
            Request::EnableHotkeys => self.set_hotkeys(true),
            Request::DisableHotkeys => self.set_hotkeys(false),
            Request::BeginDisplayShare => {
                self.begin_display_share();
            }
            Request::EndDisplayShare => self.end_display_share(),
            Request::Action(action) => self.action(action),
            Request::ProbePassive => {
                if self.show(false) {
                    self.passive = None;
                    self.panel_actions.probe_passive = true;
                }
            }
            Request::Quit => self.quit(),
        }
    }

    pub(super) fn quit(&mut self) {
        self.quitting = true;
        self.retire_panel();
        self.end();
    }

    pub(super) fn status(&self) -> HostStatus {
        HostStatus {
            host_pid: std::process::id(),
            revision: self.revision,
            desired_visible: self.desired_visible,
            visible: self.panel.as_ref().is_some_and(|panel| panel.visible),
            panel_pid: self.panel.as_ref().map(|panel| panel.process.pid()),
            panel_exit: self.panel_exit.clone(),
            session_pid: self.session.as_ref().map(|session| session.process.pid()),
            session_exit: self.session_exit.clone(),
            #[cfg(not(feature = "desktop-release"))]
            preview_evidence: freely_mac_host::local::preview_evidence_id().map(|run_id| {
                freely_mac_host::local::PreviewEvidenceStatus {
                    run_id,
                    capture_ready: self.session_snapshot.capture_ready,
                    interim_segments: self
                        .session_snapshot
                        .transcript
                        .iter()
                        .filter(|line| {
                            matches!(
                                line.timing.map(|timing| timing.detail),
                                Some(freely_mac_host::protocol::TranscriptDetail::Interim)
                            )
                        })
                        .count(),
                }
            }),
            hidden_idle: self.hidden_idle_attempt.filter(|proof| {
                proof.acknowledged_monotonic_ns.is_some()
                    && !self.desired_visible
                    && !self.quitting
                    && self.pending_start.is_none()
                    && self.panel.as_ref().is_some_and(|panel| {
                        !panel.visible
                            && !panel.is_closing()
                            && panel.process.pid() == proof.panel_pid
                            && panel.revision == proof.hide_revision
                    })
                    && self.session.is_none()
                    && self.revision == proof.hide_revision
                    && self.shell.display_share() == DisplayShare::Inactive
            }),
            hotkeys: self.hotkeys.status(),
            hotkey_tap: self.hotkeys.tap_status(),
            display_share: self.display_share_status(),
            capture_privacy: self.capture_privacy,
            draft_utf16_len: self.panel_snapshot.draft.encode_utf16().count(),
            selection: self.panel_snapshot.selection,
            route: self.panel_snapshot.route,
            scroll: self.panel_snapshot.scroll,
            draft_scroll: self.panel_snapshot.draft_scroll,
            session_status: self.session_snapshot.status.clone(),
            session_error: self.session_snapshot.error.clone(),
            transcript_segments: self.session_snapshot.transcript_segments,
            latest_final_start_seconds: self
                .session_snapshot
                .transcript
                .iter()
                .filter_map(|line| line.timing)
                .filter(|timing| timing.detail == TranscriptDetail::Final)
                .map(|timing| timing.start_seconds)
                .max(),
            audio_seconds: self.session_snapshot.audio_seconds,
            generation_status: self.session_snapshot.generation_status.clone(),
            passive: self.passive.clone(),
            error: self.error.clone(),
        }
    }
}
