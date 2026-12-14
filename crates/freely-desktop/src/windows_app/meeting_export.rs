//! Bind the native save dialog to one session and (for summaries) one
//! displayed generation. A later callback must never write a replacement.
use super::{MeetingFile, SetupWindow};
use anyhow::{bail, Context as _};
use freely_app::{AnswerSlice, TranscriptSlice};
use freely_core::{GenerationId, MeetingPeriod};
use freely_desktop::meeting_export::{format_summary, format_transcript};
use freely_storage::{DesktopSettingsStore, InterfaceLanguage};
use gpui::Context;
use std::path::Path;

// Copy the selected state before leaving the GPUI thread. In particular,
// never block transcript publication while formatting or writing a long file.
enum Snapshot {
    Transcript(TranscriptSlice),
    Summary(MeetingPeriod, String),
}

impl Snapshot {
    fn summary(answer: &AnswerSlice, expected: GenerationId) -> Option<Self> {
        if answer.presentation.displayed()?.id() != expected {
            return None;
        }
        let (period, text) = answer.completed_summary()?;
        Some(Self::Summary(period, text.to_owned()))
    }

    fn publish(
        self,
        path: &Path,
        language: InterfaceLanguage,
        save_failed: &'static str,
    ) -> anyhow::Result<()> {
        let directory = DesktopSettingsStore::default_directory().context(save_failed)?;
        if freely_storage::export_destination_is_managed(&directory, path).context(save_failed)? {
            match language {
                InterfaceLanguage::English => {
                    bail!("Choose a folder outside Freely's model and temporary files.")
                }
                InterfaceLanguage::Russian => {
                    bail!("Выберите папку вне каталогов моделей и временных файлов Freely.")
                }
            }
        }
        let markdown = path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("md"));
        let text = match self {
            Self::Transcript(transcript) => format_transcript(&transcript, markdown, language),
            Self::Summary(period, text) => format_summary(period, &text, markdown, language),
        };
        freely_desktop::export_file::publish_new_file(path, text.as_bytes()).context(save_failed)
    }
}

impl SetupWindow {
    pub(super) fn save_transcript(&mut self, cx: &mut Context<Self>) {
        self.save_meeting_file(MeetingFile::Transcript, false, false, cx);
    }

    pub(super) fn save_meeting_file(
        &mut self,
        kind: MeetingFile,
        markdown: bool,
        end_after: bool,
        cx: &mut Context<Self>,
    ) {
        if self.display_ui_hidden() || self.native_dialog_open() {
            return;
        }
        let Some(desktop) = self.desktop.as_mut() else {
            return;
        };
        let (meeting_unavailable, summary_missing, summary_changed, save_failed) =
            match desktop.settings.interface_language {
                InterfaceLanguage::English => (
                    "The meeting is no longer available.",
                    "Run Summary again before saving.",
                    "The selected summary changed. Choose it again.",
                    "Could not save the meeting file. Check the destination and try again.",
                ),
                InterfaceLanguage::Russian => (
                    "Встреча больше недоступна.",
                    "Сформируйте итоги ещё раз перед сохранением.",
                    "Выбранные итоги изменились. Выберите их ещё раз.",
                    "Не удалось сохранить файл встречи. Проверьте папку и повторите попытку.",
                ),
            };
        let Some(active) = desktop
            .meeting
            .as_mut()
            .filter(|active| !active.saving && active.confirm_end == end_after)
        else {
            return;
        };
        let Some(session_id) = active.status.session_id else {
            return;
        };
        // Pin to what the user saw, even if the worker sent a new summary
        // after this frame and before GPUI delivered the click.
        let summary_id = match kind {
            MeetingFile::Transcript => None,
            MeetingFile::Summary => {
                let Some(id) = active.summary_id() else {
                    desktop.error = Some(summary_missing.into());
                    cx.notify();
                    return;
                };
                Some(id)
            }
        };
        active.saving = true;
        let stem = match kind {
            MeetingFile::Transcript => "Freely transcript",
            MeetingFile::Summary => "Freely summary",
        };
        let extension = if markdown { "md" } else { "txt" };
        let name = format!("{stem}.{extension}");
        let selection = cx.prompt_for_new_path(Path::new(""), Some(&name));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = async {
                let Some(path) = selection.await.context(save_failed)?.context(save_failed)? else {
                    return Ok(false);
                };
                let (runtime, snapshot, language) = this.update(cx, |this, _| {
                    let desktop = this.desktop.as_ref().context(meeting_unavailable)?;
                    let active = desktop
                        .meeting
                        .as_ref()
                        .filter(|active| active.status.session_id == Some(session_id))
                        .context(meeting_unavailable)?;
                    let slices = active.meeting.slices();
                    let snapshot = if let Some(id) = summary_id {
                        Snapshot::summary(&slices.answer.borrow(), id).context(summary_changed)?
                    } else {
                        let transcript = slices.transcript.borrow();
                        if transcript.segments.is_empty() && transcript.gaps.is_empty() {
                            bail!(meeting_unavailable);
                        }
                        Snapshot::Transcript(transcript.clone())
                    };
                    Ok::<_, anyhow::Error>((
                        desktop.runtime.clone(),
                        snapshot,
                        desktop.settings.interface_language,
                    ))
                })??;
                runtime
                    .spawn_blocking(move || snapshot.publish(&path, language, save_failed))
                    .await
                    .context(save_failed)??;
                Ok::<_, anyhow::Error>(true)
            }
            .await;
            let _ = this.update(cx, |this, cx| {
                let Some(desktop) = this.desktop.as_mut() else {
                    return;
                };
                let Some(active) = desktop
                    .meeting
                    .as_mut()
                    .filter(|active| active.status.session_id == Some(session_id))
                else {
                    return;
                };
                active.saving = false;
                match result {
                    Ok(true) if end_after => this.end_meeting(cx),
                    Err(error) => desktop.error = Some(error.to_string()),
                    _ => {}
                }
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_core::{AnswerLifecycle, GenerationIdentity, QuestionState, SessionEpoch};
    use std::time::Duration;

    #[test]
    fn a_newer_completed_summary_cannot_replace_the_one_selected_for_export() {
        let question = QuestionState::manual("Summary");
        let identity = GenerationIdentity {
            session_epoch: SessionEpoch::new(1),
            generation_id: GenerationId::new(),
            question_id: question.id,
            question_revision: question.revision,
        };
        let mut answer = AnswerSlice::default();
        answer.presentation.begin(identity, question);
        assert!(answer.presentation.append("Complete summary", identity));
        assert!(answer
            .presentation
            .finish(identity, AnswerLifecycle::Completed, None, None));
        assert!(Snapshot::summary(&answer, identity.generation_id).is_none());
        let period = MeetingPeriod::trailing(Duration::from_secs(120), Duration::from_secs(60));
        let answer = answer.with_completed_summary_period(period).unwrap();
        assert!(Snapshot::summary(&answer, GenerationId::new()).is_none());
        let Some(Snapshot::Summary(saved_period, text)) =
            Snapshot::summary(&answer, identity.generation_id)
        else {
            panic!("completed summary missing")
        };
        assert_eq!(saved_period, period);
        assert_eq!(text, "Complete summary");
    }
}
