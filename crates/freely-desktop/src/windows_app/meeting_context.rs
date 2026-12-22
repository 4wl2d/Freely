use super::text_field::TextField;
use super::view::page::{self, Adaptive};
use super::view::setup::parts::Ui;
use super::writing::Writing;
use super::{Desktop, SetupWindow};
use freely_desktop::theme::space;
pub(super) use freely_desktop::windows_session::MeetingContext;
use gpui::{prelude::*, px, AppContext, Context, Div, Entity, Stateful};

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
            notes: cx.new(|cx| TextField::meeting_notes(cx).filling()),
            pinned_facts: cx.new(|cx| TextField::pinned_facts(cx).filling()),
        }
    }

    /// Nothing is written in either field.
    pub(super) fn is_empty(&self, cx: &Context<SetupWindow>) -> bool {
        [&self.notes, &self.pinned_facts]
            .into_iter()
            .all(|field| field.read(cx).value().trim().is_empty())
    }

    /// The page is there to write, so the keyboard begins in its first field.
    pub(super) fn focus(&self, cx: &mut Context<SetupWindow>) {
        self.notes.update(cx, |field, cx| field.request_focus(cx));
    }

    pub(super) fn snapshot(&self, cx: &Context<SetupWindow>) -> Option<MeetingContext> {
        Some(MeetingContext {
            notes: self.notes.read(cx).committed_value()?.to_owned(),
            pinned_facts: self.pinned_facts.read(cx).committed_value()?.to_owned(),
        })
    }
}

impl SetupWindow {
    pub(super) fn open_meeting_context_draft(&mut self, cx: &mut Context<Self>) {
        if self.display_ui_hidden()
            || self.meeting_context_draft.is_some()
            || self.pending_plan_start.is_some()
            || self.speech_consent.is_some()
            || self
                .desktop
                .as_ref()
                .is_none_or(|desktop| !desktop.is_idle())
        {
            return;
        }
        self.meeting_context_draft = Some(MeetingContextDraft::new(cx));
        cx.notify();
    }
}

/// The page behind Prepare's Meeting notes row: what the AI should know about
/// this meeting. What is written is used as it stands, so nothing here is
/// saved or applied. `instructions` opens the standing ones.
pub(super) fn render(
    desktop: &Desktop,
    draft: Option<&MeetingContextDraft>,
    transcription_only: bool,
    instructions: Stateful<Div>,
    ui: Ui<'_>,
) -> Adaptive {
    let answers = desktop.settings.has_answer_provider() && !transcription_only;
    let about = if answers {
        ui.tr(
            "Sent to your AI with every question, in this meeting only.",
            "ИИ получает это с каждым вопросом, но только на этой встрече.",
        )
    } else {
        ui.tr(
            "Only AI answers use this, and the next meeting has none.",
            "Это нужно только для ответов ИИ, а на следующей встрече их не будет.",
        )
    };
    let field = |id, label, hint, field, share| {
        ui.writing(Writing {
            id,
            label,
            hint: Some(hint),
            field,
            limit: MAX_CONTEXT_FIELD_BYTES,
            share,
            least: 2.,
            end: None,
        })
    };
    let fields = draft.map(|draft| {
        [
            field(
                "meeting-notes-name",
                ui.tr("Meeting notes", "Заметки встречи"),
                ui.tr(
                    "Who is there, and what you want from them",
                    "Кто участвует и чего вы хотите добиться",
                ),
                &draft.notes,
                3.,
            ),
            field(
                "pinned-facts-name",
                ui.tr("Pinned facts", "Закреплённые факты"),
                ui.tr(
                    "Names, numbers and dates that must be right",
                    "Имена, цифры и даты, где нельзя ошибиться",
                ),
                &draft.pinned_facts,
                2.,
            ),
        ]
    });
    ui.filled(
        false,
        page::stack()
            .gap(px(space::L))
            .child(ui.sentence(about))
            .children(fields.into_iter().flatten())
            .child(page::rows().child(instructions)),
    )
}
