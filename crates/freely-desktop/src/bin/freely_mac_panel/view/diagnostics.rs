//! State of a diagnostic save follows its originating window and session.
use super::{button, PanelView};
use crate::native::meeting_accessibility::{Frame as AccessibilityFrame, Target};
use crate::settings_window::SettingsSection;
use crate::view::text;
use crate::Message;
use freely_mac_host::protocol::{
    DiagnosticsExport, DiagnosticsOwner, DiagnosticsReply, MeetingLanguage, TranscriptExportError,
};
use gpui::{div, prelude::*, Context, Div, WindowId};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DiagnosticsOrigin {
    Primary,
    Settings(WindowId),
}

struct PendingDiagnostics {
    origin: DiagnosticsOrigin,
    export: DiagnosticsExport,
}

#[derive(Default)]
pub(super) struct Diagnostics {
    last_request: u64,
    pending: Option<PendingDiagnostics>,
    result: Option<Result<(), TranscriptExportError>>,
}

impl PanelView {
    pub(super) fn has_diagnostics_feedback(&self) -> bool {
        self.diagnostics_in_progress() || self.diagnostics.result.is_some()
    }

    pub(super) fn diagnostics_owner(&self, origin: DiagnosticsOrigin) -> Option<DiagnosticsOwner> {
        let preparation = self.preparation.as_ref()?;
        if let DiagnosticsOrigin::Settings(id) = origin {
            return (!self.session_running
                && !preparation.submitting
                && self.settings.as_ref().is_some_and(|settings| {
                    settings.id == id && settings.section == SettingsSection::Diagnostics
                }))
            .then_some(DiagnosticsOwner::Preparation);
        }
        if self.settings.is_some() {
            return None;
        }
        if self.session_running {
            if self.end_confirmation.is_some()
                || self.screen_picker.is_open()
                || self.presentation_picker.is_open()
            {
                return None;
            }
            return self
                .session
                .diagnostics_session_id
                .as_ref()
                .map(|session_id| DiagnosticsOwner::Session {
                    session_id: session_id.clone(),
                });
        }
        // Diagnostics is always available in Settings. Keep the direct action
        // for a failed start and builds without that Settings surface.
        ((self.session.error.is_some()
            || (preparation.is_preparing() && self.hint_shortcut.state.is_none()))
            && !preparation.submitting
            && !self.plan_settings_open()
            && !self.custom_answers.open
            && !self.meeting_context.is_open()
            && !self.cloud_speech.open
            && !self.cloud_speech.awaiting_consent()
            && !self.local_answers.as_ref().is_some_and(|local| local.open)
            && !self.api_answers.as_ref().is_some_and(|api| api.open))
        .then_some(DiagnosticsOwner::Preparation)
    }

    pub(crate) fn choose_diagnostics(
        &mut self,
        origin: DiagnosticsOrigin,
    ) -> Option<(u64, DiagnosticsOwner, MeetingLanguage)> {
        if self.diagnostics.pending.is_some() {
            return None;
        }
        let owner = self.diagnostics_owner(origin)?;
        let language = self.preparation.as_ref()?.choices.interface_language;
        let request_id = self.diagnostics.last_request.checked_add(1)?;
        self.diagnostics.last_request = request_id;
        self.diagnostics.result = None;
        self.diagnostics.pending = Some(PendingDiagnostics {
            origin,
            export: DiagnosticsExport {
                request_id,
                owner: owner.clone(),
                destination: String::new(),
            },
        });
        Some((request_id, owner, language))
    }

    pub(crate) fn diagnostics_destination(
        &mut self,
        request_id: u64,
        result: Result<Option<String>, TranscriptExportError>,
    ) -> Option<DiagnosticsExport> {
        let origin = self.diagnostics_origin(request_id)?;
        let owner = self.diagnostics_owner(origin);
        let request = self
            .diagnostics
            .pending
            .as_mut()
            .map(|request| &mut request.export)
            .filter(|request| request.destination.is_empty())?;
        if owner.as_ref() != Some(&request.owner) {
            self.cancel_diagnostics();
            return None;
        }
        match result {
            Ok(Some(destination)) => {
                request.destination = destination;
                Some(request.clone())
            }
            Ok(None) => {
                self.cancel_diagnostics();
                None
            }
            Err(error) => {
                self.cancel_diagnostics();
                self.diagnostics.result = Some(Err(error));
                None
            }
        }
    }

    pub(crate) fn preparation_diagnostics_path(&self, request_id: u64) -> Option<&str> {
        let request = self.diagnostics.pending.as_ref()?;
        let export = &request.export;
        (export.request_id == request_id
            && !export.destination.is_empty()
            && export.owner == DiagnosticsOwner::Preparation
            && self.diagnostics_owner(request.origin) == Some(DiagnosticsOwner::Preparation))
        .then_some(export.destination.as_str())
    }

    pub(crate) fn diagnostics_origin(&self, request_id: u64) -> Option<DiagnosticsOrigin> {
        self.diagnostics
            .pending
            .as_ref()
            .and_then(|request| (request.export.request_id == request_id).then_some(request.origin))
    }

    pub(crate) fn cancel_settings_diagnostics(&mut self, id: WindowId) {
        if self
            .diagnostics
            .pending
            .as_ref()
            .is_some_and(|request| request.origin == DiagnosticsOrigin::Settings(id))
        {
            self.cancel_diagnostics();
        }
    }

    pub(crate) fn diagnostics_result(&mut self, reply: DiagnosticsReply) {
        if self.diagnostics.pending.as_ref().is_some_and(|request| {
            request.export.request_id == reply.request_id && !request.export.destination.is_empty()
        }) {
            self.diagnostics.pending = None;
            self.diagnostics.result = Some(reply.result);
        }
    }

    pub(crate) fn cancel_diagnostics(&mut self) -> bool {
        self.diagnostics.pending.take().is_some()
    }

    pub(crate) fn diagnostics_in_progress(&self) -> bool {
        self.diagnostics.pending.is_some()
    }

    pub(crate) fn cancel_stale_diagnostics(&mut self) -> bool {
        self.diagnostics.pending.as_ref().is_some_and(|request| {
            self.diagnostics_owner(request.origin).as_ref() != Some(&request.export.owner)
        }) && self.cancel_diagnostics()
    }

    pub(super) fn diagnostics_controls(
        &self,
        language: MeetingLanguage,
        origin: DiagnosticsOrigin,
        accessibility: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Div {
        let tr = |english, russian| text(language, english, russian);
        let status = self.diagnostics.result.map(|result| match result {
            Ok(()) => tr("Report saved.", "Отчёт сохранён."),
            Err(TranscriptExportError::Unavailable) => tr(
                "Diagnostics are unavailable for this window.",
                "Диагностика недоступна для этого окна.",
            ),
            Err(TranscriptExportError::Destination) => {
                tr("Choose a JSON file.", "Выберите файл JSON.")
            }
            Err(TranscriptExportError::ManagedDestination) => tr(
                "Choose a folder outside Freely's model and temporary files.",
                "Выберите папку вне каталогов моделей и временных файлов Freely.",
            ),
            Err(TranscriptExportError::WriteFailed) => tr(
                "The report could not be saved.",
                "Не удалось сохранить отчёт.",
            ),
        });
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .flex_none()
            .when_else(
                self.diagnostics_in_progress(),
                |row| {
                    row.child(diagnostics_status(
                        tr("Saving diagnostics…", "Сохраняем диагностику…"),
                        accessibility,
                    ))
                },
                |row| {
                    row.child(
                        button(
                            "save-diagnostics",
                            tr("Save diagnostics", "Сохранить диагностику"),
                            false,
                        )
                        .on_click(cx.listener(move |view, _, _, _| {
                            let _ = view.send.send(Message::ChooseDiagnostics(origin));
                        }))
                        .relative()
                        .when_some(accessibility, |button, frame| {
                            button.child(frame.diagnostics_marker(
                                tr("Save diagnostics", "Сохранить диагностику"),
                                origin,
                            ))
                        }),
                    )
                },
            )
            .when_some(
                status.filter(|_| !self.diagnostics_in_progress()),
                |row, status| row.child(diagnostics_status(status, accessibility)),
            )
    }
}

fn diagnostics_status(status: &'static str, accessibility: Option<&AccessibilityFrame>) -> Div {
    div()
        .relative()
        .when_some(accessibility, |row, frame| {
            row.child(frame.marker(
                Target::DiagnosticsStatus,
                status.into(),
                Some(status.into()),
            ))
        })
        .child(status)
}
