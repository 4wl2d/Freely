use crate::preparation::text;
use crate::Message;
use block2::RcBlock;
use freely_mac_host::protocol::{
    DiagnosticsOwner, ExportDocument, MeetingLanguage, TranscriptExport, TranscriptExportError,
};
use objc2::rc::Retained;
use objc2_app_kit::{
    NSModalResponse, NSModalResponseCancel, NSModalResponseOK, NSSavePanel, NSWindow,
};
use objc2_foundation::{MainThreadMarker, NSArray, NSString};
use std::cell::RefCell;
use std::rc::Rc;
use tokio::sync::mpsc::UnboundedSender;
use uuid::Uuid;

#[derive(Default)]
struct State {
    revision: u64,
    panel: Option<Retained<NSSavePanel>>,
}

#[derive(Default)]
pub struct ExportDialog(Rc<RefCell<State>>);

impl ExportDialog {
    pub fn show(
        &self,
        window: &NSWindow,
        mtm: MainThreadMarker,
        revision: Uuid,
        export: TranscriptExport,
        send: UnboundedSender<Message>,
    ) -> bool {
        let (stem, prompt) = match &export.document {
            ExportDocument::Transcript => (
                text(export.language, "Freely transcript", "Транскрипт Freely"),
                text(
                    export.language,
                    "Save the retained transcript before ending the meeting.",
                    "Сохраните доступный транскрипт перед завершением встречи.",
                ),
            ),
            ExportDocument::Summary { .. } => (
                text(export.language, "Freely summary", "Итоги Freely"),
                text(
                    export.language,
                    "Save the generated summary before ending the meeting.",
                    "Сохраните сгенерированные итоги перед завершением встречи.",
                ),
            ),
        };
        self.show_path(
            window,
            mtm,
            stem,
            prompt,
            export.format.extension(),
            move |result| {
                let _ = send.send(Message::TranscriptDestination(
                    revision,
                    result.map(|path| {
                        path.map(|destination| TranscriptExport {
                            destination,
                            ..export.clone()
                        })
                    }),
                ));
            },
        )
    }

    pub fn show_diagnostics(
        &self,
        window: &NSWindow,
        mtm: MainThreadMarker,
        request_id: u64,
        owner: &DiagnosticsOwner,
        language: MeetingLanguage,
        send: UnboundedSender<Message>,
    ) -> bool {
        let stem = text(language, "Freely diagnostics", "Диагностика Freely");
        let prompt = match owner {
            DiagnosticsOwner::Preparation => text(
                language,
                "Save a diagnostic report for meeting preparation.",
                "Сохраните отчёт о диагностике подготовки встречи.",
            ),
            DiagnosticsOwner::Session { .. } => text(
                language,
                "Save a diagnostic report for the current meeting.",
                "Сохраните отчёт о диагностике текущей встречи.",
            ),
        };
        self.show_path(window, mtm, stem, prompt, "json", move |result| {
            let _ = send.send(Message::DiagnosticsDestination { request_id, result });
        })
    }

    fn show_path(
        &self,
        window: &NSWindow,
        mtm: MainThreadMarker,
        stem: &str,
        prompt: &str,
        suffix: &str,
        respond: impl Fn(Result<Option<String>, TranscriptExportError>) + 'static,
    ) -> bool {
        if !window.isVisible() || self.0.borrow().panel.is_some() {
            return false;
        }
        let panel = NSSavePanel::savePanel(mtm);
        let extension = NSString::from_str(suffix);
        let types = NSArray::from_slice(&[&*extension]);
        // Keep both exports on the existing AppKit file-type API.
        #[allow(deprecated)]
        panel.setAllowedFileTypes(Some(&types));
        panel.setAllowsOtherFileTypes(false);
        panel.setExtensionHidden(false);
        panel.setNameFieldStringValue(&NSString::from_str(&format!("{stem}.{suffix}")));
        panel.setMessage(Some(&NSString::from_str(prompt)));

        let revision = {
            let mut state = self.0.borrow_mut();
            state.revision = state.revision.wrapping_add(1);
            state.panel = Some(panel.clone());
            state.revision
        };
        let state = Rc::downgrade(&self.0);
        let completion = RcBlock::new(move |response: NSModalResponse| {
            let Some(state) = state.upgrade() else { return };
            let panel = {
                let mut state = state.borrow_mut();
                if state.revision != revision {
                    return;
                }
                state.panel.take()
            };
            let result = if response == NSModalResponseOK {
                panel
                    .and_then(|panel| panel.URL())
                    .filter(|url| url.isFileURL())
                    .and_then(|url| url.path())
                    .map(|path| Some(path.to_string()))
                    .ok_or(TranscriptExportError::Destination)
            } else {
                Ok(None)
            };
            respond(result);
        });
        panel.beginSheetModalForWindow_completionHandler(window, &completion);
        true
    }

    pub fn cancel(&self) -> bool {
        let panel = {
            let mut state = self.0.borrow_mut();
            state.revision = state.revision.wrapping_add(1);
            state.panel.take()
        };
        if let Some(panel) = panel {
            // The completion is fenced before AppKit starts closing the owned sheet.
            if let Some(parent) = panel.sheetParent() {
                parent.endSheet_returnCode(&panel, NSModalResponseCancel);
            }
            panel.orderOut(None);
            return !panel.isVisible();
        }
        true
    }
}
