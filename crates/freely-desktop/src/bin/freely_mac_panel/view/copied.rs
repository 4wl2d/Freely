//! The sign on a button that its words are on the clipboard now. Nothing
//! else on the page tells that a press on Copy did anything.
use super::PanelView;
use freely_desktop::icons::Icon;
use gpui::Context;
use std::time::{Duration, Instant};

/// Which button put words on the clipboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Copied {
    Answer,
    Selection,
}

impl Copied {
    pub(super) const WORD: (&'static str, &'static str) = ("Copied", "Скопировано");
    const SAID_FOR: Duration = Duration::from_secs(2);
}

impl PanelView {
    /// Says for a moment that `what` was copied.
    pub(crate) fn note_copied(&mut self, what: Copied, cx: &mut Context<Self>) {
        self.copied = Some((what, Instant::now()));
        cx.notify();
        cx.spawn(async move |view, cx| {
            cx.background_executor().timer(Copied::SAID_FOR).await;
            let _ = view.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    pub(super) fn just_copied(&self, what: Copied) -> bool {
        self.copied
            .is_some_and(|(copied, at)| copied == what && at.elapsed() < Copied::SAID_FOR)
    }

    pub(super) fn copy_icon(&self, what: Copied) -> Icon {
        if self.just_copied(what) {
            Icon::Check
        } else {
            Icon::Copy
        }
    }
}
