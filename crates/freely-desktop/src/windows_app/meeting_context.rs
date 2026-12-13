use super::context_settings;
use super::text_field::TextField;
use super::view::Style;
use super::SetupWindow;
pub(super) use freely_desktop::windows_session::MeetingContext;
use gpui::{div, prelude::*, AppContext, Context, Div, Entity, FontWeight};

pub(super) const MAX_CONTEXT_FIELD_BYTES: usize = 900;

pub(super) struct MeetingContextDraft {
    notes: Entity<TextField>,
    pinned_facts: Entity<TextField>,
}

impl MeetingContextDraft {
    pub(super) fn composing(&self, cx: &Context<SetupWindow>) -> bool {
        self.notes.read(cx).composing() || self.pinned_facts.read(cx).composing()
    }

    fn new(cx: &mut Context<SetupWindow>) -> Self {
        Self {
            notes: cx.new(TextField::meeting_notes),
            pinned_facts: cx.new(TextField::pinned_facts),
        }
    }

    pub(super) fn snapshot(&self, cx: &Context<SetupWindow>) -> Option<MeetingContext> {
        Some(MeetingContext {
            notes: self.notes.read(cx).committed_value()?.to_owned(),
            pinned_facts: self.pinned_facts.read(cx).committed_value()?.to_owned(),
        })
    }
}

impl SetupWindow {
    fn open_meeting_context_draft(&mut self, cx: &mut Context<Self>) {
        if self.display_ui_hidden()
            || self.meeting_context_draft.is_some()
            || self.pending_plan_start.is_some()
            || self.speech_consent.is_some()
            || self
                .desktop
                .as_ref()
                .is_none_or(|desktop| desktop.meeting.is_some() || desktop.stopping)
        {
            return;
        }
        self.meeting_context_draft = Some(MeetingContextDraft::new(cx));
        cx.notify();
    }

    fn clear_meeting_context_draft(&mut self, cx: &mut Context<Self>) {
        if self.meeting_context_draft.take().is_some() {
            cx.notify();
        }
    }
}

pub(super) fn render(
    draft: Option<&MeetingContextDraft>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let card = style
        .box_()
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .child(style.t("Meeting context", "Контекст встречи")),
        )
        .child(context_settings::entry(style, cx));
    let Some(draft) = draft else {
        return card.child(style.control(
            cx,
            "open-meeting-context",
            style.t("Add notes or facts", "Добавить заметки или факты"),
            false,
            SetupWindow::open_meeting_context_draft,
        ));
    };

    card.child(style.muted(style.t(
        "For this meeting only. Your answer model can receive this context when generating replies.",
        "Только для этой встречи. Модель может получить этот контекст при подготовке ответа.",
    )))
    .child(style.muted(format!(
        "{} {MAX_CONTEXT_FIELD_BYTES} {}",
        style.t("Up to", "До"),
        style.t("UTF-8 bytes per field.", "байт UTF-8 на поле."),
    )))
    .child(
        div()
            .font_weight(FontWeight::SEMIBOLD)
            .child(style.t("Meeting notes (optional)", "Заметки встречи (необязательно)")),
    )
    .child(draft.notes.clone())
    .child(
        div().font_weight(FontWeight::SEMIBOLD).child(style.t(
            "Pinned facts (optional)",
            "Закреплённые факты (необязательно)",
        )),
    )
    .child(draft.pinned_facts.clone())
    .child(style.control(
        cx,
        "clear-meeting-context",
        style.t("Clear notes and facts", "Очистить заметки и факты"),
        false,
        SetupWindow::clear_meeting_context_draft,
    ))
}
