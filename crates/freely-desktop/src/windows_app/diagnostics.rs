use super::accessibility::{invoke_setup, Frame, Target};
use super::session::diagnostics::OwnedRecording;
use super::settings_window::{parts, rows, Section};
use super::view::Style;
use super::SetupWindow;
use freely_app::SessionStatusSlice;
use freely_core::{SessionPhase, SourceStatus};
use freely_desktop::export_file::publish_new_file;
use freely_desktop::icons::Icon;
use freely_desktop::kit::{self, Role};
use freely_desktop::page::stack;
use freely_desktop::theme::{space, text, Tone};
use freely_diag::{DiagnosticReport, DiagnosticValue, FREELY_LOG};
use freely_storage::{export_destination_is_managed, DesktopSettingsStore};
use gpui::{div, prelude::*, px, Context, Div, Window};
use std::collections::BTreeMap;
use std::io;
use std::path::Path;

#[derive(Clone, Copy, Default)]
pub(super) enum Export {
    #[default]
    Idle,
    Saving,
    Saved,
    Failed(ExportFailure),
}

#[derive(Clone, Copy)]
pub(super) enum ExportFailure {
    Picker,
    ManagedDestination,
    DestinationExists,
    Save,
}

impl Export {
    pub(super) fn busy(self) -> bool {
        matches!(self, Self::Saving)
    }
}

impl SetupWindow {
    pub(super) fn diagnostics_visible(&self) -> bool {
        !self.display_ui_hidden()
            && !self
                .display_share
                .as_ref()
                .is_some_and(|owner| owner.confirming)
            && self.answer_setup.is_none()
            && self.chatgpt_settings.is_none()
            && self.grok_build_settings.is_none()
            && self.context_settings.is_none()
            && self.speech_setup.is_none()
            && self.speech_consent.is_none()
            && self.pending_plan_start.is_none()
            && self.desktop.as_ref().is_some_and(|desktop| {
                !desktop.stopping
                    && desktop
                        .meeting
                        .as_ref()
                        .is_none_or(|live| !live.confirm_end)
            })
    }

    pub(super) fn can_save_diagnostic_report(&self) -> bool {
        self.diagnostics_visible() && !self.native_dialog_open()
    }

    pub(super) fn save_diagnostic_report(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current_route = self.primary_window(window)
            || self.settings_for_window(window).is_some_and(|settings| {
                settings.section == Section::Diagnostics && self.settings_chrome_visible()
            });
        if !current_route
            || !self.settings_accepts_control(window)
            || !self.can_save_diagnostic_report()
        {
            return;
        }
        // GPUI queues the native dialog, so take ownership before requesting it.
        self.diagnostic_export = Export::Saving;
        let selection = cx.prompt_for_new_path(Path::new(""), Some("Freely diagnostics.json"));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let outcome = match selection.await {
                Ok(Ok(Some(path))) => {
                    let picked = this
                        .update(cx, |this, _| {
                            if this.display_ui_hidden() || !this.diagnostic_export.busy() {
                                return None;
                            }
                            let desktop = this.desktop.as_ref()?;
                            let audio = &desktop.settings.preferences.audio;
                            let state = report_state(
                                desktop.meeting.as_ref().map(|live| &live.status),
                                u8::from(audio.microphone_enabled)
                                    + u8::from(audio.system_audio_enabled),
                                desktop.settings.cloud_speech.is_some(),
                            );
                            Some((
                                desktop.runtime.clone(),
                                state,
                                desktop.meeting.as_ref().map(|live| live.meeting.clone()),
                                desktop.owned_session_diagnostics.clone(),
                            ))
                        })
                        .ok()
                        .flatten();
                    if let Some((runtime, state, meeting, owned)) = picked {
                        match runtime
                            .spawn(async move {
                                if let Some(meeting) = meeting {
                                    meeting.refresh_owned_diagnostics().await;
                                }
                                tokio::task::spawn_blocking(move || {
                                    let recording = owned.as_ref().and_then(|owner| owner.latest());
                                    write_report(&path, state, recording)
                                })
                                .await
                                .map_err(|_| ExportFailure::Save)?
                            })
                            .await
                        {
                            Ok(Ok(())) => Export::Saved,
                            Ok(Err(failure)) => Export::Failed(failure),
                            Err(_) => Export::Failed(ExportFailure::Save),
                        }
                    } else {
                        Export::Idle
                    }
                }
                Ok(Ok(None)) => Export::Idle,
                Ok(Err(_)) | Err(_) => Export::Failed(ExportFailure::Picker),
            };
            let _ = this.update(cx, |this, cx| {
                this.diagnostic_export = outcome;
                cx.notify();
            });
        })
        .detach();
    }
}

fn report_state(
    status: Option<&SessionStatusSlice>,
    configured_sources: u8,
    cloud_speech_configured: bool,
) -> BTreeMap<&'static str, DiagnosticValue> {
    let phase = match status.map_or(SessionPhase::Idle, |status| status.phase) {
        SessionPhase::Idle => "idle",
        SessionPhase::Preparing => "preparing",
        SessionPhase::Running => "running",
        SessionPhase::Paused => "paused",
        SessionPhase::Recovering => "recovering",
        SessionPhase::Stopping => "stopping",
    };
    let active_sources = status.map_or(0, |status| {
        status
            .sources
            .values()
            .filter(|source| matches!(source, SourceStatus::Running))
            .count()
    });
    BTreeMap::from([
        ("sessionPhase", DiagnosticValue::state(phase)),
        (
            "captureStarted",
            DiagnosticValue::flag(status.is_some_and(|status| status.capture_started)),
        ),
        (
            "configuredSources",
            DiagnosticValue::int(configured_sources),
        ),
        ("activeSources", DiagnosticValue::int(active_sources)),
        (
            "elapsedSeconds",
            DiagnosticValue::number(status.map_or(0.0, |status| status.elapsed_seconds)),
        ),
        (
            "cloudSpeechConfigured",
            DiagnosticValue::flag(cloud_speech_configured),
        ),
    ])
}

fn write_report(
    path: &Path,
    state: BTreeMap<&'static str, DiagnosticValue>,
    owned_meeting_recording: Option<OwnedRecording>,
) -> Result<(), ExportFailure> {
    let directory = DesktopSettingsStore::default_directory().map_err(|_| ExportFailure::Save)?;
    if export_destination_is_managed(&directory, path).map_err(|_| ExportFailure::Save)? {
        return Err(ExportFailure::ManagedDestination);
    }
    let report = WindowsDiagnosticReport {
        panel: DiagnosticReport::new(&FREELY_LOG, state),
        owned_meeting_recording,
    };
    let bytes = serde_json::to_vec_pretty(&report).map_err(|_| ExportFailure::Save)?;
    publish_report(path, &bytes)
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct WindowsDiagnosticReport {
    #[serde(flatten)]
    panel: DiagnosticReport,
    #[serde(skip_serializing_if = "Option::is_none")]
    owned_meeting_recording: Option<OwnedRecording>,
}

/// Freely never writes over a file, also when Windows asked about it.
pub(super) const NAME_TAKEN: (&str, &str) = (
    "A file with this name is already there. Choose a new name.",
    "Файл с таким именем уже есть. Выберите новое имя.",
);

fn publish_report(path: &Path, bytes: &[u8]) -> Result<(), ExportFailure> {
    publish_new_file(path, bytes).map_err(|error| match error.kind() {
        io::ErrorKind::AlreadyExists => ExportFailure::DestinationExists,
        _ => ExportFailure::Save,
    })
}

/// What the report holds and leaves out. `DiagnosticReport::new`,
/// `report_state` and the recording of the meeting's own process fill it.
fn contents(style: Style) -> ([&'static str; 3], [&'static str; 3]) {
    (
        [
            style.t(
                "Freely's version, the processor type and count, and memory use.",
                "Версия Freely, тип и число процессоров, расход памяти.",
            ),
            style.t(
                "What each part of Freely was doing, with counts and timings.",
                "Что делала каждая часть Freely, со счётчиками и замерами времени.",
            ),
            style.t(
                "Kinds of errors, linked by random numbers instead of names.",
                "Виды ошибок, связанные случайными номерами вместо названий.",
            ),
        ],
        [
            style.t(
                "Audio, transcripts, answers, screenshots or anything you typed.",
                "Звук, транскрипты, ответы, снимки экрана и всё, что вы ввели.",
            ),
            style.t(
                "Passwords, keys or account details.",
                "Пароли, ключи и данные учётных записей.",
            ),
            style.t(
                "Device names, app and window titles, or file locations.",
                "Названия устройств, приложений, окон и расположение файлов.",
            ),
        ],
    )
}

fn export_status(export: Export, style: Style) -> Option<(Tone, &'static str)> {
    Some(match export {
        Export::Idle => return None,
        Export::Saving => (Tone::Neutral, style.t("Saving report…", "Сохраняем отчёт…")),
        Export::Saved => (
            Tone::Success,
            style.t("Diagnostic report saved.", "Отчёт о диагностике сохранён."),
        ),
        Export::Failed(ExportFailure::Picker) => (
            Tone::Danger,
            style.t(
                "Windows could not open the save dialog.",
                "Windows не удалось открыть диалог сохранения.",
            ),
        ),
        Export::Failed(ExportFailure::ManagedDestination) => (
            Tone::Warning,
            style.t(
                "Freely keeps its own data in that folder. Choose another one.",
                "В этой папке Freely хранит свои данные. Выберите другую.",
            ),
        ),
        Export::Failed(ExportFailure::DestinationExists) => {
            (Tone::Warning, style.t(NAME_TAKEN.0, NAME_TAKEN.1))
        }
        Export::Failed(ExportFailure::Save) => (
            Tone::Danger,
            style.t(
                "Could not save the diagnostic report. Try another folder.",
                "Не удалось сохранить отчёт о диагностике. Попробуйте другую папку.",
            ),
        ),
    })
}

/// The button that saves the report and what came of it.
fn save_controls(
    view: &SetupWindow,
    accessibility: Option<&Frame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let theme = style.theme;
    let save = style.t("Save diagnostics…", "Сохранить диагностику…");
    let target = Target::SaveDiagnosticReport;
    let ready = view.can_save_diagnostic_report();
    let button = kit::button("save-diagnostic-report", save)
        .icon(Icon::Export)
        .role(Role::Secondary)
        .disabled(!ready)
        .build(theme);
    let button = if ready {
        parts::marked(
            parts::on_activate(button, cx, move |view, window, cx| {
                invoke_setup(target, view, window, cx)
            }),
            accessibility,
            target,
            save,
        )
    } else {
        button
            .relative()
            .children(accessibility.map(|frame| frame.disabled_marker(target, save.to_owned())))
    };
    let status = export_status(view.diagnostic_export, style).map(|(tone, status)| {
        let line = if view.diagnostic_export.busy() {
            kit::working_line(theme, "diagnostic-report-saving", status)
        } else {
            kit::status_line(theme, tone, status)
        };
        parts::marked(line, accessibility, Target::DiagnosticReportStatus, status)
    });
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(space::M))
        .child(rows::fitting(button))
        .children(status)
}

/// The report during a meeting, when Settings cannot open: one line and the
/// button.
pub(super) fn render(
    view: &SetupWindow,
    accessibility: Option<&Frame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let disclosure = style.t(
        "A diagnostic report says what Freely was doing. It holds no audio, text or names, and Freely never sends it.",
        "Отчёт о диагностике показывает, что делал Freely. В нём нет звука, текста и названий, и Freely никуда его не отправляет.",
    );
    stack()
        .gap(px(space::M))
        .child(parts::marked(
            kit::help(style.theme, disclosure),
            accessibility,
            Target::DiagnosticReportDisclosure,
            disclosure,
        ))
        .child(save_controls(view, accessibility, style, cx))
}

/// The Diagnostics page: what the report holds, what it never holds, and the
/// button that saves it.
pub(super) fn render_page(
    view: &SetupWindow,
    accessibility: Option<&Frame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let theme = style.theme;
    let (included, excluded) = contents(style);
    let (holds, never) = (
        style.t("What the report contains", "Что входит в отчёт"),
        style.t("Never included", "Никогда не входит"),
    );
    let promise = style.t(
        "Freely saves the report only where you choose and never sends it. Attach it yourself when you report a problem.",
        "Freely сохраняет отчёт только туда, куда вы укажете, и никуда его не отправляет. Приложите его сами, когда сообщаете о проблеме.",
    );
    let spoken = format!(
        "{holds}: {} {never}: {}",
        included.join(" "),
        excluded.join(" ")
    );
    rows::untitled()
        .row(parts::marked(
            rows::list(
                theme,
                holds,
                included,
                Icon::Check,
                theme.palette.tone(Tone::Success),
            ),
            accessibility,
            Target::DiagnosticReportDisclosure,
            &spoken,
        ))
        .row(rows::list(
            theme,
            never,
            excluded,
            Icon::Close,
            theme.palette.muted,
        ))
        .row(
            rows::row()
                .child(
                    parts::readable(style.muted(promise), accessibility, promise)
                        .text_size(text::body()),
                )
                .child(save_controls(view, accessibility, style, cx)),
        )
        .build(theme)
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_diag::DiagnosticRecorder;

    #[test]
    fn publishing_a_report_preserves_an_existing_destination() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("report.json");
        assert!(publish_report(&path, b"first").is_ok());
        assert!(matches!(
            publish_report(&path, b"second"),
            Err(ExportFailure::DestinationExists)
        ));
        assert_eq!(std::fs::read(path).unwrap(), b"first");
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[test]
    fn report_state_contains_only_safe_fields_from_live_status() {
        use freely_core::AudioSource;

        let status = SessionStatusSlice {
            phase: SessionPhase::Running,
            capture_started: true,
            sources: [(AudioSource::LocalUser, SourceStatus::Running)].into(),
            preparation_stage: Some("PRIVATE WINDOW TITLE".into()),
            error: Some("PRIVATE ERROR TEXT".into()),
            elapsed_seconds: 6.5,
            ..Default::default()
        };
        let panel = DiagnosticReport::new(
            &DiagnosticRecorder::new(16, false),
            report_state(Some(&status), 2, false),
        );
        let expected = serde_json::to_value(&panel).unwrap();
        let report = serde_json::to_vec_pretty(&WindowsDiagnosticReport {
            panel,
            owned_meeting_recording: None,
        })
        .unwrap();
        let parsed: serde_json::Value = serde_json::from_slice(&report).unwrap();
        assert_eq!(parsed, expected);
        assert_eq!(parsed["schemaVersion"], 1);
        assert_eq!(
            parsed["state"],
            serde_json::json!({
                "sessionPhase": "running",
                "captureStarted": "true",
                "configuredSources": "2",
                "activeSources": "1",
                "elapsedSeconds": "6.5",
                "cloudSpeechConfigured": "false",
            })
        );
        assert!(!report
            .windows(b"PRIVATE".len())
            .any(|window| window == b"PRIVATE"));
    }
}
