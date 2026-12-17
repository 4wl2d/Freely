//! Save dialogs are attached to their originating window. A reply may outlive
//! its document or Settings surface, so validate ownership again on return.
use super::{publish, PanelRuntime};
use crate::settings_window::SettingsWindow;
use crate::view::{DiagnosticsOrigin, EndChoice, EndChoiceEffect};
use crate::Message;
use freely_desktop::macos_diagnostics;
use freely_diag::DiagnosticValue;
use freely_mac_host::protocol::{
    DiagnosticsReply, PanelEvent, TranscriptExport, TranscriptExportError,
};
use gpui::AsyncApp;
use objc2_app_kit::NSWindow;
use uuid::Uuid;

impl PanelRuntime {
    pub(super) fn end_choice(
        &self,
        cx: &mut AsyncApp,
        revision: Uuid,
        choice: EndChoice,
    ) -> anyhow::Result<()> {
        if !self.panel.window.isVisible() {
            return Ok(());
        }
        let effect = self.window.update(cx, |view, _, cx| {
            let effect = view.choose_end(revision, choice);
            if effect.is_some() {
                cx.notify();
            }
            effect
        })?;
        match effect {
            Some(EndChoiceEffect::ChooseDestination(export)) => {
                if !self.export_dialog.show(
                    &self.panel.window,
                    self.mtm,
                    revision,
                    export,
                    self.send.clone(),
                ) {
                    let _ = self.send.send(Message::TranscriptDestination(
                        revision,
                        Err(TranscriptExportError::Unavailable),
                    ));
                }
            }
            Some(EndChoiceEffect::End) => self.publish_end(cx)?,
            Some(EndChoiceEffect::Cancelled) => self.panel.set_editor_visible(true),
            None => {}
        }
        Ok(())
    }

    pub(super) fn transcript_destination(
        &self,
        cx: &mut AsyncApp,
        revision: Uuid,
        result: Result<Option<TranscriptExport>, TranscriptExportError>,
    ) -> anyhow::Result<()> {
        if !self.panel.window.isVisible() {
            return Ok(());
        }
        let export = self.window.update(cx, |view, _, cx| {
            let export = view.received_destination(revision, result);
            cx.notify();
            export
        })?;
        if let Some(export) = export {
            publish(&PanelEvent::SaveTranscriptAndEnd(export))?;
        }
        Ok(())
    }

    pub(super) fn export_failed(
        &self,
        cx: &mut AsyncApp,
        error: TranscriptExportError,
    ) -> anyhow::Result<()> {
        self.window.update(cx, |view, _, cx| {
            view.export_failed(error);
            cx.notify();
        })?;
        Ok(())
    }

    pub(super) fn choose_diagnostics(
        &self,
        cx: &mut AsyncApp,
        origin: DiagnosticsOrigin,
    ) -> anyhow::Result<()> {
        let Some(owner_window) =
            diagnostics_window(origin, &self.panel.window, self.settings.as_ref())
        else {
            return Ok(());
        };
        let request = self.window.update(cx, |view, _, cx| {
            let request = view.choose_diagnostics(origin);
            if request.is_some() {
                cx.notify();
            }
            request
        })?;
        if let Some((request_id, owner, language)) = request {
            if !self.export_dialog.show_diagnostics(
                owner_window,
                self.mtm,
                request_id,
                &owner,
                language,
                self.send.clone(),
            ) {
                let _ = self.send.send(Message::DiagnosticsDestination {
                    request_id,
                    result: Err(TranscriptExportError::Unavailable),
                });
            }
        }
        Ok(())
    }

    pub(super) fn diagnostics_destination(
        &self,
        cx: &mut AsyncApp,
        request_id: u64,
        result: Result<Option<String>, TranscriptExportError>,
    ) -> anyhow::Result<()> {
        let export = self.window.update(cx, |view, _, cx| {
            let origin = view.diagnostics_origin(request_id)?;
            let export = if diagnostics_window(origin, &self.panel.window, self.settings.as_ref())
                .is_some()
            {
                view.diagnostics_destination(request_id, result)
            } else {
                view.cancel_diagnostics();
                None
            };
            cx.notify();
            export
        })?;
        if let Some(export) = export {
            publish(&PanelEvent::SaveDiagnostics(export))?;
        }
        Ok(())
    }

    pub(super) fn preparation_diagnostics(
        &self,
        cx: &mut AsyncApp,
        request_id: u64,
        host_error: bool,
    ) -> anyhow::Result<()> {
        let request = self.window.update(cx, |view, _, cx| {
            if view.cancel_stale_diagnostics() {
                cx.notify();
            }
            let origin = view.diagnostics_origin(request_id)?;
            view.preparation_diagnostics_path(request_id)
                .map(|path| (path.to_owned(), origin))
        })?;
        if let Some((path, origin)) = request {
            let result = if diagnostics_window(origin, &self.panel.window, self.settings.as_ref())
                .is_some()
            {
                macos_diagnostics::save_report(
                    &path,
                    [
                        ("scope", DiagnosticValue::state("meeting_preparation")),
                        ("phase", DiagnosticValue::state("idle")),
                        ("hostHasError", DiagnosticValue::flag(host_error)),
                    ]
                    .into_iter()
                    .collect(),
                )
            } else {
                Err(TranscriptExportError::Unavailable)
            };
            self.window.update(cx, |view, _, cx| {
                view.diagnostics_result(DiagnosticsReply { request_id, result });
                cx.notify();
            })?;
        }
        Ok(())
    }

    pub(super) fn diagnostics_result(
        &self,
        cx: &mut AsyncApp,
        reply: DiagnosticsReply,
    ) -> anyhow::Result<()> {
        self.window.update(cx, |view, _, cx| {
            view.diagnostics_result(reply);
            cx.notify();
        })?;
        Ok(())
    }
}

fn diagnostics_window<'a>(
    origin: DiagnosticsOrigin,
    primary: &'a NSWindow,
    settings: Option<&'a SettingsWindow>,
) -> Option<&'a NSWindow> {
    match origin {
        DiagnosticsOrigin::Primary if settings.is_none() && primary.isVisible() => Some(primary),
        DiagnosticsOrigin::Settings(id) => settings
            .filter(|settings| settings.id() == id && settings.is_visible())
            .map(SettingsWindow::native_window),
        DiagnosticsOrigin::Primary => None,
    }
}
