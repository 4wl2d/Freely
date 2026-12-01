use crate::preparation::text;
use crate::Message;
use block2::RcBlock;
use freely_mac_host::protocol::{ExportDocument, TranscriptExport, TranscriptExportError};
use objc2::rc::Retained;
use objc2_app_kit::{
    NSModalResponse, NSModalResponseCancel, NSModalResponseOK, NSSavePanel, NSWindow,
};
use objc2_foundation::{MainThreadMarker, NSArray, NSString};
use std::cell::RefCell;
use std::rc::Rc;
use tokio::sync::mpsc::UnboundedSender;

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
        export: TranscriptExport,
        send: UnboundedSender<Message>,
    ) -> bool {
        if !window.isVisible() || self.0.borrow().panel.is_some() {
            return false;
        }

        let panel = NSSavePanel::savePanel(mtm);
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
        let suffix = export.format.extension();
        let extension = NSString::from_str(suffix);
        let types = NSArray::from_slice(&[&*extension]);
        // NSSavePanel's extension API avoids introducing a framework dependency for two suffixes.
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
                    .map(|path| {
                        Some(TranscriptExport {
                            destination: path.to_string(),
                            ..export.clone()
                        })
                    })
                    .ok_or(TranscriptExportError::Destination)
            } else {
                Ok(None)
            };
            let _ = send.send(Message::TranscriptDestination(result));
        });
        panel.beginSheetModalForWindow_completionHandler(window, &completion);
        true
    }

    pub fn cancel(&self) {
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
        }
    }
}
