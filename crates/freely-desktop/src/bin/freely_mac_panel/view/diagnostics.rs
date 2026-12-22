//! State of a diagnostic save follows its originating window and session.
use super::{ChromeAction, PanelView};
use crate::appearance::theme;
use crate::native::meeting_accessibility::{Frame as AccessibilityFrame, Target};
use crate::settings_window::SettingsSection;
use crate::view::text;
use crate::Message;
use freely_desktop::icons::Icon;
use freely_desktop::kit::{self, Role, Size};
use freely_desktop::theme::{space, Theme, Tone};
use freely_mac_host::protocol::{
    DiagnosticsExport, DiagnosticsOwner, DiagnosticsReply, MeetingLanguage, TranscriptExportError,
};
use gpui::{div, prelude::*, px, AnyElement, Context, Div, WindowId};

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
    /// Where the last report was written, for Show in Finder.
    saved: Option<String>,
    /// The last save dialog was closed without choosing a file.
    cancelled: bool,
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
        self.diagnostics.saved = None;
        self.diagnostics.cancelled = false;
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
                // The person closed the save dialog: say that nothing was
                // saved, so the page does not look unchanged.
                self.cancel_diagnostics();
                self.diagnostics.cancelled = true;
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
            let destination = self
                .diagnostics
                .pending
                .take()
                .map(|request| request.export.destination);
            self.diagnostics.saved = destination.filter(|_| reply.result.is_ok());
            self.diagnostics.result = Some(reply.result);
        }
    }

    /// The report written by the last successful save.
    pub(crate) fn diagnostics_report(&self) -> Option<&str> {
        self.diagnostics
            .saved
            .as_deref()
            .filter(|_| matches!(self.diagnostics.result, Some(Ok(()))))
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

    fn diagnostics_outcome(&self, language: MeetingLanguage) -> Option<(Tone, &'static str)> {
        let tr = |english, russian| text(language, english, russian);
        if self.diagnostics.result.is_none() && self.diagnostics.cancelled {
            return Some((
                Tone::Neutral,
                tr(
                    "No report was saved. Choose Save diagnostics to try again.",
                    "Отчёт не сохранён. Чтобы попробовать снова, нажмите «Сохранить диагностику».",
                ),
            ));
        }
        self.diagnostics.result.map(|result| match result {
            Ok(()) => (Tone::Success, tr("Report saved.", "Отчёт сохранён.")),
            Err(TranscriptExportError::Unavailable) => (
                Tone::Warning,
                tr(
                    "Diagnostics are unavailable for this window.",
                    "Диагностика недоступна для этого окна.",
                ),
            ),
            Err(TranscriptExportError::Destination) => (
                Tone::Warning,
                tr("Choose a JSON file.", "Выберите файл JSON."),
            ),
            Err(TranscriptExportError::ManagedDestination) => (
                Tone::Warning,
                tr(
                    "Choose a folder outside Freely's model and temporary files.",
                    "Выберите папку вне каталогов моделей и временных файлов Freely.",
                ),
            ),
            Err(TranscriptExportError::WriteFailed) => (
                Tone::Danger,
                tr(
                    "The report could not be saved. Choose another folder and try again.",
                    "Не удалось сохранить отчёт. Выберите другую папку и повторите попытку.",
                ),
            ),
        })
    }

    /// Save diagnostics, its progress or result, and Show in Finder once a
    /// report exists.
    fn diagnostics_parts(
        &self,
        language: MeetingLanguage,
        origin: DiagnosticsOrigin,
        accessibility: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        let tr = |english, russian| text(language, english, russian);
        let theme = theme();
        if self.diagnostics_in_progress() {
            return vec![diagnostics_status(
                theme,
                Tone::Neutral,
                tr("Saving diagnostics…", "Сохраняем диагностику…"),
                accessibility,
            )
            .into_any_element()];
        }
        let label = tr("Save diagnostics…", "Сохранить диагностику…");
        let mut parts = vec![kit::button("save-diagnostics", label)
            .icon(Icon::Export)
            .role(Role::Secondary)
            .size(Size::Regular)
            .build(theme)
            .on_click(cx.listener(move |view, _, _, _| {
                let _ = view.send.send(Message::ChooseDiagnostics(origin));
            }))
            .relative()
            .max_w_full()
            .when_some(accessibility, |button, frame| {
                button.child(frame.diagnostics_marker(label, origin))
            })
            .into_any_element()];
        if let Some((tone, status)) = self.diagnostics_outcome(language) {
            parts.push(diagnostics_status(theme, tone, status, accessibility).into_any_element());
        }
        if self.diagnostics_report().is_some() {
            // The same size as Save diagnostics beside it.
            let action = ChromeAction::RevealDiagnostics;
            let label = tr("Show in Finder", "Показать в Finder");
            let send = self.send.clone();
            parts.push(
                kit::button("show-diagnostics-report", label)
                    .icon(Icon::Folder)
                    .role(Role::Secondary)
                    .size(Size::Regular)
                    .build(theme)
                    .on_click(move |_, _, _| {
                        let _ = send.send(Message::Chrome(action));
                    })
                    .relative()
                    .max_w_full()
                    .when_some(accessibility, |button, frame| {
                        button.child(frame.choice_marker(
                            "freely-show-diagnostics-report".into(),
                            label.into(),
                            crate::native::meeting_accessibility::Choice::Chrome(action),
                        ))
                    })
                    .into_any_element(),
            );
        }
        parts
    }

    pub(super) fn diagnostics_controls(
        &self,
        language: MeetingLanguage,
        origin: DiagnosticsOrigin,
        accessibility: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Div {
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(space::M))
            .flex_none()
            .children(self.diagnostics_parts(language, origin, accessibility, cx))
    }

    /// After a failed start: what the report holds and how to save it.
    pub(super) fn diagnostics_banner(
        &self,
        language: MeetingLanguage,
        accessibility: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Div {
        let tr = |english, russian| text(language, english, russian);
        let mut banner = kit::banner(
            Tone::Danger,
            tr(
                "Save diagnostics to report this problem",
                "Сохраните диагностику, чтобы сообщить о проблеме",
            ),
        )
        .body(report_contents(language).summary());
        for part in self.diagnostics_parts(language, DiagnosticsOrigin::Primary, accessibility, cx)
        {
            banner = banner.action(part);
        }
        banner.build(theme()).flex_none()
    }
}

/// What a diagnostics report holds and leaves out, shared by the
/// Diagnostics page and the banner after a failed start.
pub(super) struct ReportContents {
    pub(super) included: [&'static str; 3],
    pub(super) excluded: [&'static str; 3],
}

impl ReportContents {
    /// Both lists in two sentences, for a banner or VoiceOver.
    pub(super) fn summary(&self) -> String {
        format!("{} {}", self.included.join(" "), self.excluded.join(" "))
    }
}

pub(super) fn report_contents(language: MeetingLanguage) -> ReportContents {
    let tr = |english, russian| text(language, english, russian);
    ReportContents {
        included: [
            // DiagnosticReport::new records these environment values.
            tr(
                "Freely's version, the processor type and count, and memory use.",
                "Версия Freely, тип и число процессоров, расход памяти.",
            ),
            tr(
                "What each part of Freely was doing, with counts and timings.",
                "Что делала каждая часть Freely, со счётчиками и замерами времени.",
            ),
            tr(
                "Kinds of errors, linked by random numbers instead of names.",
                "Виды ошибок, связанные случайными номерами вместо названий.",
            ),
        ],
        excluded: [
            tr(
                "Never: audio, transcripts, answers, screenshots or anything you typed.",
                "Никогда: звук, транскрипты, ответы, снимки экрана и всё, что вы ввели.",
            ),
            tr(
                "Never: passwords, keys or account details.",
                "Никогда: пароли, ключи и данные учётных записей.",
            ),
            tr(
                "Never: device names, app and window titles, or file locations.",
                "Никогда: названия устройств, приложений, окон и расположение файлов.",
            ),
        ],
    }
}

fn diagnostics_status(
    theme: Theme,
    tone: Tone,
    status: &'static str,
    accessibility: Option<&AccessibilityFrame>,
) -> Div {
    div()
        .relative()
        .min_w_0()
        .when_some(accessibility, |row, frame| {
            row.child(frame.marker(
                Target::DiagnosticsStatus,
                status.into(),
                Some(status.into()),
            ))
        })
        .child(kit::status_line(theme, tone, status))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::tests::active_panel;
    use freely_mac_host::protocol::{SessionSnapshot, SessionStatus};

    #[test]
    fn a_cancelled_save_says_so_and_a_saved_report_offers_show_in_finder() {
        let mut view = active_panel(SessionSnapshot {
            status: SessionStatus::Running,
            diagnostics_session_id: Some("meeting".into()),
            ..Default::default()
        });
        let (request, ..) = view
            .choose_diagnostics(DiagnosticsOrigin::Primary)
            .expect("a meeting can save diagnostics");
        assert!(view.diagnostics_destination(request, Ok(None)).is_none());
        assert!(!view.diagnostics_in_progress());
        let (tone, words) = view
            .diagnostics_outcome(MeetingLanguage::English)
            .expect("closing the dialog is reported");
        assert_eq!(tone, Tone::Neutral);
        assert!(words.starts_with("No report was saved"), "{words}");
        assert!(view.diagnostics_report().is_none());

        // A new attempt clears it; a saved report can be shown in Finder.
        let (request, ..) = view
            .choose_diagnostics(DiagnosticsOrigin::Primary)
            .expect("a second attempt");
        assert!(view.diagnostics_outcome(MeetingLanguage::English).is_none());
        assert!(view
            .diagnostics_destination(request, Ok(Some("/Users/test/report.json".into())))
            .is_some());
        view.diagnostics_result(DiagnosticsReply {
            request_id: request,
            result: Ok(()),
        });
        assert_eq!(view.diagnostics_report(), Some("/Users/test/report.json"));
        assert_eq!(
            view.diagnostics_outcome(MeetingLanguage::Russian)
                .map(|(tone, _)| tone),
            Some(Tone::Success)
        );
    }
}
