//! Audio controls act on the phase and interruption revision the user saw.
//! Resume preserves individually muted inputs across a meeting-wide pause.

use super::{SessionCoordinator, SessionSpeech, SessionState};
use freely_core::{AudioSource, SessionPhase, SourceStatus};
use freely_storage::AudioPreferences;
use std::sync::Arc;

impl SessionState {
    fn stale_interruption(&self, revision: Option<u64>) -> bool {
        revision.is_some_and(|revision| revision != self.interruption_revision)
    }

    fn resume_sources(&self) -> Vec<AudioSource> {
        // A failed input might be the only recovery route. Never unmute a
        // different individually paused input to recover it.
        let mut sources = self.paused_together.clone();
        if sources.is_empty() {
            sources.extend(AudioSource::ALL.into_iter().filter(|source| {
                matches!(
                    self.lifecycle.sources().get(source),
                    Some(SourceStatus::Failed(_))
                )
            }));
            if sources.is_empty() {
                // The user paused every source individually.
                sources.extend(AudioSource::ALL);
            }
        }
        sources.retain(|&source| self.source_enabled(source));
        sources
    }
}

impl SessionCoordinator {
    pub fn update_source_settings(&self, audio: &AudioPreferences) {
        let mut st = self.inner.lock();
        if !matches!(st.speech, SessionSpeech::Local) {
            return;
        }
        let previous = st.preferences.audio.clone();
        let mic_status = st.lifecycle.sources().get(&AudioSource::LocalUser).cloned();
        if !matches!(
            mic_status,
            Some(SourceStatus::Running | SourceStatus::Preparing)
        ) {
            st.preferences.audio.microphone_device_uid = audio.microphone_device_uid.clone();
            st.preferences.audio.microphone_enabled = audio.microphone_enabled;
        }
        let sys_status = st
            .lifecycle
            .sources()
            .get(&AudioSource::SystemAudio)
            .cloned();
        if !matches!(
            sys_status,
            Some(SourceStatus::Running | SourceStatus::Preparing)
        ) {
            st.preferences.audio.system_scope = audio.system_scope;
            st.preferences.audio.application_bundle_id = audio.application_bundle_id.clone();
            st.preferences.audio.system_audio_enabled = audio.system_audio_enabled;
        }
        if previous != st.preferences.audio {
            self.slices.settings.send_modify(|settings| {
                settings.preferences.audio = st.preferences.audio.clone();
            });
        }
    }

    pub fn toggle_source(self: &Arc<Self>, source: AudioSource) {
        self.toggle_source_checked(source, None, None);
    }

    /// Commit only the individual transition shown by the meeting controls.
    pub fn toggle_source_if(self: &Arc<Self>, source: AudioSource, was_paused: bool) {
        self.toggle_source_checked(source, Some(was_paused), None);
    }

    pub fn toggle_source_if_current(
        self: &Arc<Self>,
        source: AudioSource,
        was_paused: bool,
        interruption_revision: u64,
    ) {
        self.toggle_source_checked(source, Some(was_paused), Some(interruption_revision));
    }

    fn toggle_source_checked(
        self: &Arc<Self>,
        source: AudioSource,
        was_paused: Option<bool>,
        interruption_revision: Option<u64>,
    ) {
        let mut st = self.inner.lock();
        if st.stale_interruption(interruption_revision) {
            return;
        }
        let phase = st.lifecycle.phase();
        if !matches!(
            phase,
            SessionPhase::Running | SessionPhase::Recovering | SessionPhase::Paused
        ) {
            return;
        }
        let status = st.lifecycle.sources().get(&source);
        if let Some(was_paused) = was_paused {
            if st.system_paused
                || !matches!(
                    (was_paused, status),
                    (true, Some(SourceStatus::Paused)) | (false, Some(SourceStatus::Running))
                )
            {
                return;
            }
        }
        let running = match status {
            Some(SourceStatus::Running | SourceStatus::Preparing) => false,
            _ => {
                if !st.source_enabled(source) {
                    return;
                }
                st.system_paused = false;
                st.paused_together.clear();
                st.lifecycle.resume();
                true
            }
        };
        self.request_source_locked(&mut st, source, running);
        if st.sources.values().all(|capture| !capture.desired_running) {
            st.lifecycle.pause();
            if let Some(generator) = &st.generation {
                generator.cancel_foreground();
            }
        }
        self.publish_status_locked(&st);
    }

    /// Retry only a failed, admitted source, preserving the other source's capture and consent.
    pub fn resume_failed_source(self: &Arc<Self>, source: AudioSource) {
        self.resume_failed_source_checked(source, None);
    }

    pub fn resume_failed_source_if_current(
        self: &Arc<Self>,
        source: AudioSource,
        interruption_revision: u64,
    ) {
        self.resume_failed_source_checked(source, Some(interruption_revision));
    }

    fn resume_failed_source_checked(
        self: &Arc<Self>,
        source: AudioSource,
        interruption_revision: Option<u64>,
    ) {
        let mut st = self.inner.lock();
        if st.stale_interruption(interruption_revision) {
            return;
        }
        if !matches!(
            st.lifecycle.phase(),
            SessionPhase::Running | SessionPhase::Recovering
        ) || !matches!(
            st.lifecycle.sources().get(&source),
            Some(SourceStatus::Failed(_))
        ) || !st.source_enabled(source)
        {
            return;
        }
        self.request_source_locked(&mut st, source, true);
        self.publish_status_locked(&st);
    }

    pub fn pause_or_resume(self: &Arc<Self>) {
        self.toggle_pause(None, None);
    }

    /// Apply a pause control only to the phase the user saw.
    pub fn pause_or_resume_if(self: &Arc<Self>, was_paused: bool) {
        self.toggle_pause(Some(was_paused), None);
    }

    /// A queued Resume must not acknowledge a newer interruption.
    pub fn pause_or_resume_if_current(
        self: &Arc<Self>,
        was_paused: bool,
        interruption_revision: u64,
    ) {
        self.toggle_pause(Some(was_paused), Some(interruption_revision));
    }

    fn toggle_pause(
        self: &Arc<Self>,
        was_paused: Option<bool>,
        interruption_revision: Option<u64>,
    ) {
        let mut st = self.inner.lock();
        if st.stale_interruption(interruption_revision) {
            return;
        }
        let paused = st.lifecycle.phase() == SessionPhase::Paused;
        if was_paused.is_some_and(|expected| expected != paused) {
            return;
        }
        if matches!(
            st.lifecycle.phase(),
            SessionPhase::Idle | SessionPhase::Stopping
        ) {
            return;
        }
        if paused {
            let sources = st.resume_sources();
            if !sources.is_empty() {
                st.system_paused = false;
                st.paused_together.clear();
                st.lifecycle.resume();
                for source in sources {
                    self.request_source_locked(&mut st, source, true);
                }
            }
        } else {
            self.pause_all_locked(&mut st);
        }
        self.publish_status_locked(&st);
    }

    pub(super) fn pause_all_locked(self: &Arc<Self>, st: &mut SessionState) {
        if st.lifecycle.phase() == SessionPhase::Preparing {
            let epoch = st.lifecycle.epoch();
            st.lifecycle.ready(epoch);
        }
        // Snapshot before lifecycle.pause changes Running to Paused. Repeated
        // sleep/lock events must retain the first pause's source selection.
        let active: Vec<_> = AudioSource::ALL
            .into_iter()
            .filter(|source| {
                matches!(
                    st.lifecycle.sources().get(source),
                    Some(SourceStatus::Running | SourceStatus::Preparing)
                )
            })
            .collect();
        if !st.lifecycle.pause() {
            return;
        }
        if let Some(generator) = &st.generation {
            generator.cancel_foreground();
        }
        for &source in &active {
            self.request_source_locked(st, source, false);
        }
        st.paused_together = active;
    }

    pub async fn pause_for_system_event(self: &Arc<Self>) {
        let mut status = self.slices.subscribe_session_status();
        let epoch = {
            let mut st = self.inner.lock();
            if matches!(
                st.lifecycle.phase(),
                SessionPhase::Idle | SessionPhase::Stopping
            ) {
                return;
            }
            st.interruption_revision = st.interruption_revision.wrapping_add(1);
            st.system_paused = true;
            self.pause_all_locked(&mut st);
            if st.lifecycle.phase() != SessionPhase::Paused {
                return;
            }
            if let Some(generator) = &st.generation {
                generator.cancel_background_summary();
            }
            self.publish_status_locked(&st);
            st.lifecycle.epoch()
        };
        loop {
            let awaiting_pause = {
                let st = self.inner.lock();
                st.lifecycle.epoch() == epoch
                    && st.lifecycle.phase() == SessionPhase::Paused
                    && st.has_source_operations()
            };
            if !awaiting_pause || status.changed().await.is_err() {
                break;
            }
        }
    }
}
