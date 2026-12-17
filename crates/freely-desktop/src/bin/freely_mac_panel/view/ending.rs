//! An export confirmation belongs to a particular session document.
//! Replacing it invalidates retained buttons and outstanding save dialogs.
use super::{button, PanelView};
use crate::appearance::colors;
use crate::native::meeting_accessibility::{Frame as AccessibilityFrame, Target};
use crate::view::text;
use crate::Message;
use freely_mac_host::protocol::{
    ExportDocument, MeetingLanguage, SessionSnapshot, TranscriptExport, TranscriptExportError,
    TranscriptExportFormat,
};
use gpui::{div, prelude::*, rgb, Context, Div, Stateful};
use uuid::Uuid;

pub(super) enum EndConfirmation {
    Confirm {
        revision: Uuid,
        error: Option<TranscriptExportError>,
    },
    ChoosingDestination {
        revision: Uuid,
        export: TranscriptExport,
    },
    Saving,
    Ending,
}

impl EndConfirmation {
    fn confirm(error: Option<TranscriptExportError>) -> Self {
        Self::Confirm {
            revision: Uuid::new_v4(),
            error,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum EndChoice {
    SaveTranscript(TranscriptExportFormat),
    SaveSummary(TranscriptExportFormat),
    EndWithoutSaving,
    Cancel,
}

pub(crate) enum EndChoiceEffect {
    ChooseDestination(TranscriptExport),
    End,
    Cancelled,
}

impl PanelView {
    /// A cancelled sheet must not leave a retained panel in the choosing
    /// state. An export already handed to the host still owns its receipt.
    pub(crate) fn cancel_destination(&mut self) {
        if matches!(
            self.end_confirmation,
            Some(EndConfirmation::ChoosingDestination { .. })
        ) {
            self.end_confirmation = Some(EndConfirmation::confirm(None));
        }
    }

    pub(super) fn reconcile_export(&mut self, running: bool, snapshot: &SessionSnapshot) -> bool {
        let export_expired = matches!(&self.end_confirmation,
            Some(EndConfirmation::ChoosingDestination { export, .. })
                if snapshot.export_session_id(&export.document) != Some(export.session_id.as_str())
        );
        if !running {
            self.end_confirmation = None;
        } else if export_expired {
            self.end_confirmation = Some(EndConfirmation::confirm(Some(
                TranscriptExportError::Unavailable,
            )));
        } else {
            match &mut self.end_confirmation {
                Some(EndConfirmation::Confirm { revision, .. })
                    if self.session.transcript_export_id != snapshot.transcript_export_id
                        || self.session.summary_export != snapshot.summary_export =>
                {
                    // An action sampled for an older document cannot select its replacement.
                    *revision = Uuid::new_v4();
                }
                _ => {}
            }
        }
        export_expired
    }

    pub(crate) fn choose_end(
        &mut self,
        revision: Uuid,
        choice: EndChoice,
    ) -> Option<EndChoiceEffect> {
        if !self.session_running
            || self.compact_meeting
            || self.settings.is_some()
            || !matches!(&self.end_confirmation,
                Some(EndConfirmation::Confirm { revision: current, .. }) if *current == revision)
        {
            return None;
        }
        let (document, format) = match choice {
            EndChoice::SaveTranscript(format) => (ExportDocument::Transcript, format),
            EndChoice::SaveSummary(format) => (
                ExportDocument::Summary {
                    answer_id: self.session.summary_export.as_ref()?.answer_id.clone(),
                },
                format,
            ),
            EndChoice::EndWithoutSaving => {
                self.end_confirmation = Some(EndConfirmation::Ending);
                return Some(EndChoiceEffect::End);
            }
            EndChoice::Cancel => {
                self.end_confirmation = None;
                return Some(EndChoiceEffect::Cancelled);
            }
        };
        let language = self.preparation.as_ref()?.choices.interface_language;
        let session_id = self.session.export_session_id(&document)?.to_string();
        let export = TranscriptExport {
            session_id,
            document,
            format,
            language,
            destination: String::new(),
        };
        self.end_confirmation = Some(EndConfirmation::ChoosingDestination {
            revision,
            export: export.clone(),
        });
        Some(EndChoiceEffect::ChooseDestination(export))
    }

    pub(crate) fn received_destination(
        &mut self,
        revision: Uuid,
        result: Result<Option<TranscriptExport>, TranscriptExportError>,
    ) -> Option<TranscriptExport> {
        let Some(EndConfirmation::ChoosingDestination {
            revision: current,
            export: pending,
        }) = &self.end_confirmation
        else {
            return None;
        };
        if revision != *current {
            return None;
        }
        match result {
            Ok(Some(export))
                if self.session_running
                    && pending.format == export.format
                    && pending.document == export.document
                    && pending.session_id == export.session_id
                    && self.session.export_session_id(&export.document)
                        == Some(export.session_id.as_str()) =>
            {
                self.end_confirmation = Some(EndConfirmation::Saving);
                Some(export)
            }
            Ok(Some(_)) => {
                self.end_confirmation = Some(EndConfirmation::confirm(Some(
                    TranscriptExportError::Unavailable,
                )));
                None
            }
            Ok(None) => {
                self.end_confirmation = Some(EndConfirmation::confirm(None));
                None
            }
            Err(error) => {
                self.end_confirmation = Some(EndConfirmation::confirm(Some(error)));
                None
            }
        }
    }

    pub(crate) fn export_failed(&mut self, error: TranscriptExportError) {
        if matches!(self.end_confirmation, Some(EndConfirmation::Saving)) {
            self.end_confirmation = Some(EndConfirmation::confirm(Some(error)));
        }
    }

    pub(crate) fn can_confirm_end(&self) -> bool {
        self.session_running && self.preparation.is_some() && self.end_confirmation.is_none()
    }

    pub(crate) fn confirm_end(&mut self) {
        if self.can_confirm_end() {
            self.end_confirmation = Some(EndConfirmation::confirm(None));
        }
    }

    fn end_choice_button(
        &self,
        id: &'static str,
        label: &'static str,
        revision: Uuid,
        choice: EndChoice,
        accessibility: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        button(id, label, false)
            .when(matches!(choice, EndChoice::EndWithoutSaving), |button| {
                button.text_color(rgb(colors().danger))
            })
            .on_click(cx.listener(move |view, _, _, _| {
                let _ = view.send.send(Message::EndChoice(revision, choice));
            }))
            .relative()
            .when_some(accessibility, |button, frame| {
                button.child(frame.end_choice_marker(label, revision, choice))
            })
    }

    pub(super) fn end_options(
        &self,
        state: &EndConfirmation,
        language: MeetingLanguage,
        accessibility: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Div {
        let tr = |english, russian| text(language, english, russian);
        let static_text = |target, label: String| {
            div()
                .relative()
                .when_some(accessibility, |row, frame| {
                    row.child(frame.marker(target, label.clone(), Some(label.clone())))
                })
                .child(label)
        };
        let panel = div()
            .flex_none()
            .flex()
            .flex_col()
            .gap_3()
            .p_3()
            .rounded_lg()
            .bg(colors().card());
        let status = |label: &str| static_text(Target::EndStatus, label.into());
        let (revision, error) = match state {
            EndConfirmation::Confirm { revision, error } => (*revision, error),
            EndConfirmation::ChoosingDestination { .. } => {
                return panel.child(status(tr(
                    "Choose where to save the file…",
                    "Выберите место сохранения…",
                )));
            }
            EndConfirmation::Saving => {
                return panel.child(status(tr("Saving file…", "Сохранение файла…")));
            }
            EndConfirmation::Ending => {
                return panel.child(status(tr("Ending meeting…", "Завершение встречи…")));
            }
        };
        let action = |id, label, choice| {
            self.end_choice_button(id, label, revision, choice, accessibility, cx)
        };
        let mut actions = div().flex().flex_wrap().gap_2();
        if self.session.transcript_export_id.is_some() {
            actions = actions
                .child(action(
                    "end-save-txt",
                    tr("Transcript TXT", "Транскрипт TXT"),
                    EndChoice::SaveTranscript(TranscriptExportFormat::Text),
                ))
                .child(action(
                    "end-save-markdown",
                    tr("Transcript Markdown", "Транскрипт Markdown"),
                    EndChoice::SaveTranscript(TranscriptExportFormat::Markdown),
                ));
        }
        if self.session.summary_export.is_some() {
            actions = actions
                .child(action(
                    "end-save-summary-txt",
                    tr("Summary TXT", "Итоги TXT"),
                    EndChoice::SaveSummary(TranscriptExportFormat::Text),
                ))
                .child(action(
                    "end-save-summary-markdown",
                    tr("Summary Markdown", "Итоги Markdown"),
                    EndChoice::SaveSummary(TranscriptExportFormat::Markdown),
                ));
        }
        let exportable =
            self.session.transcript_export_id.is_some() || self.session.summary_export.is_some();
        let message = error.map(|error| match error {
            TranscriptExportError::Unavailable => tr(
                "The selected document is unavailable. Check the meeting and try again.",
                "Выбранные данные недоступны. Проверьте состояние встречи и повторите попытку.",
            ),
            TranscriptExportError::Destination => tr(
                "Choose a file with the selected extension.",
                "Выберите файл с нужным расширением.",
            ),
            TranscriptExportError::ManagedDestination => tr(
                "Choose a folder outside Freely's model and temporary files.",
                "Выберите папку вне каталогов моделей и временных файлов Freely.",
            ),
            TranscriptExportError::WriteFailed => tr(
                "The file could not be saved. Choose a writable location.",
                "Не удалось сохранить файл. Выберите папку с правом записи.",
            ),
        });
        let prompt = if exportable {
            tr(
                "Save a file before ending?",
                "Сохранить файл перед завершением?",
            )
        } else {
            tr("End this meeting?", "Завершить встречу?")
        };
        panel
            .child(
                static_text(Target::EndPrompt, prompt.into())
                    .font_weight(gpui::FontWeight::SEMIBOLD),
            )
            .child(div().text_sm().child(tr(
                "Ending clears this meeting’s transcript, answers and draft.",
                "После завершения встречи транскрипт, ответы и черновик будут удалены.",
            )))
            .when_some(self.session.summary_export.as_ref(), |panel, summary| {
                panel.child(
                    static_text(
                        Target::EndSummary,
                        format!(
                            "{} · {}",
                            tr("Generated summary", "Сгенерированные итоги"),
                            summary.period_label
                        ),
                    )
                    .text_sm(),
                )
            })
            .when_some(message, |panel, message| {
                panel.child(status(message).text_color(rgb(colors().danger)))
            })
            .when(exportable, |panel| panel.child(actions))
            .child(
                div()
                    .mt_2()
                    .flex()
                    .flex_wrap()
                    .gap_3()
                    .child(action(
                        "end-cancel",
                        tr("Cancel", "Отмена"),
                        EndChoice::Cancel,
                    ))
                    .child(action(
                        "end-skip-save",
                        tr("End without saving", "Завершить без сохранения"),
                        EndChoice::EndWithoutSaving,
                    )),
            )
    }
}
