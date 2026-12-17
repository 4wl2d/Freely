use super::{sharing_control as control, sharing_text, AccessibilityFrame, PanelView, Target};
use crate::view::text;
use freely_mac_host::protocol::{
    MeetingLanguage, PresentationAction, PresentationData, PresentationFailure, PresentationPhase,
    PresentationReply, PresentationRequest, PresentationSource, PresentationStatus,
};
use gpui::{div, prelude::*, rgb, Context, Div, Stateful};

#[derive(Clone, PartialEq)]
pub enum Action {
    Open,
    Close,
    Refresh,
    RequestPermission,
    Select(String),
    Start(String),
    Stop,
    ApproveAnswer {
        output_revision: u64,
        answer_id: String,
    },
    ClearAnswer,
}

#[derive(Default)]
pub(crate) struct PresentationPicker {
    next_request: u64,
    state: Option<Picker>,
}

struct Picker {
    session_id: String,
    sources: Vec<PresentationSource>,
    selected: Option<String>,
    pending: Option<(u64, Pending)>,
    error: Option<PresentationFailure>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pending {
    Sources,
    Permission,
    Start,
    Stop,
    Approve,
    Clear,
}

impl Picker {
    fn pending(&self) -> Option<Pending> {
        self.pending.map(|(_, pending)| pending)
    }

    fn take_pending(&mut self, reply: &PresentationReply) -> Option<Pending> {
        if self.session_id != reply.session_id || self.pending?.0 != reply.request_id {
            return None;
        }
        self.pending.take().map(|(_, pending)| pending)
    }

    fn can_stop(&self, status: &PresentationStatus) -> bool {
        self.pending() != Some(Pending::Stop)
            && (status.phase != PresentationPhase::Idle || self.pending() == Some(Pending::Start))
    }

    fn can_clear(&self, status: &PresentationStatus) -> bool {
        !matches!(self.pending(), Some(Pending::Clear | Pending::Stop))
            && (status.shows_answer || self.pending() == Some(Pending::Approve))
    }
}

fn can_pick_source(status: &PresentationStatus) -> bool {
    matches!(
        status.phase,
        PresentationPhase::Idle | PresentationPhase::Neutral
    )
}

impl PresentationPicker {
    pub(crate) fn is_open(&self) -> bool {
        self.state.is_some()
    }

    pub(crate) fn close(&mut self) {
        self.state = None;
    }

    pub(crate) fn update_session(&mut self, status: Option<&PresentationStatus>) {
        if self.state.as_ref().is_some_and(|picker| {
            status.map(|status| status.session_id.as_str()) != Some(picker.session_id.as_str())
        }) {
            self.close();
        }
    }

    fn request(
        &mut self,
        action: PresentationAction,
        pending: Pending,
    ) -> Option<PresentationRequest> {
        let picker = self.state.as_mut()?;
        self.next_request = self.next_request.wrapping_add(1).max(1);
        picker.pending = Some((self.next_request, pending));
        picker.error = None;
        Some(PresentationRequest {
            request_id: self.next_request,
            session_id: picker.session_id.clone(),
            action,
        })
    }

    pub(crate) fn action(
        &mut self,
        action: Action,
        status: Option<&PresentationStatus>,
        visible_answer_id: Option<&str>,
    ) -> Option<PresentationRequest> {
        if matches!(action, Action::Close) {
            self.close();
            return None;
        }
        let status = status?;
        if matches!(action, Action::Open) && self.state.is_none() {
            self.state = Some(Picker {
                session_id: status.session_id.clone(),
                sources: Vec::new(),
                selected: None,
                pending: None,
                error: None,
            });
            return self.request(PresentationAction::List, Pending::Sources);
        }
        let picker = self
            .state
            .as_mut()
            .filter(|picker| picker.session_id == status.session_id)?;
        let ready = picker.pending.is_none();
        match action {
            Action::Refresh if ready => {
                picker.selected = None;
                picker.sources.clear();
                self.request(PresentationAction::List, Pending::Sources)
            }
            Action::RequestPermission
                if ready && picker.error == Some(PresentationFailure::PermissionRequired) =>
            {
                self.request(PresentationAction::RequestPermission, Pending::Permission)
            }
            Action::Select(source_id)
                if ready
                    && can_pick_source(status)
                    && picker
                        .sources
                        .iter()
                        .any(|source| !source.is_display && source.id == source_id) =>
            {
                picker.selected = Some(source_id);
                picker.error = None;
                None
            }
            Action::Start(source_id)
                if ready
                    && can_pick_source(status)
                    && picker.selected.as_ref() == Some(&source_id) =>
            {
                self.request(
                    PresentationAction::Start {
                        source_id,
                        display_crop: None,
                    },
                    Pending::Start,
                )
            }
            Action::Stop if picker.can_stop(status) => {
                self.request(PresentationAction::Stop, Pending::Stop)
            }
            Action::ApproveAnswer {
                output_revision,
                answer_id,
            } if ready
                && status.phase == PresentationPhase::Live
                && status.output_revision == output_revision
                && status.current_answer_id.as_ref() == Some(&answer_id)
                && visible_answer_id == Some(answer_id.as_str()) =>
            {
                self.request(
                    PresentationAction::ApproveAnswer {
                        output_revision,
                        answer_id,
                    },
                    Pending::Approve,
                )
            }
            Action::ClearAnswer if picker.can_clear(status) => {
                self.request(PresentationAction::ClearAnswer, Pending::Clear)
            }
            _ => None,
        }
    }

    pub(crate) fn received(
        &mut self,
        reply: PresentationReply,
        status: Option<&PresentationStatus>,
    ) -> Option<PresentationRequest> {
        if status.map(|status| status.session_id.as_str()) != Some(reply.session_id.as_str()) {
            return None;
        }
        let picker = self.state.as_mut()?;
        let pending = picker.take_pending(&reply)?;
        match (pending, reply.result) {
            (_, Err(error)) => {
                if matches!(
                    error,
                    PresentationFailure::SourceUnavailable | PresentationFailure::Stale
                ) {
                    picker.selected = None;
                }
                picker.error = Some(error);
            }
            (Pending::Sources, Ok(PresentationData::Sources(sources))) => {
                picker.sources = sources
                    .into_iter()
                    .filter(|source| !source.is_display)
                    .collect();
            }
            (Pending::Permission, Ok(PresentationData::Accepted)) => {
                picker.sources.clear();
                picker.selected = None;
                return self.request(PresentationAction::List, Pending::Sources);
            }
            (
                Pending::Start | Pending::Stop | Pending::Approve | Pending::Clear,
                Ok(PresentationData::Accepted),
            ) => {}
            _ => picker.error = Some(PresentationFailure::Stale),
        }
        None
    }
}

pub(super) fn render(
    presentation: &PresentationPicker,
    status: &PresentationStatus,
    capture_privacy: bool,
    language: MeetingLanguage,
    accessibility: Option<&AccessibilityFrame>,
    cx: &Context<PanelView>,
) -> Div {
    let content = div().flex().flex_col().gap_2();
    let Some(picker) = &presentation.state else {
        return content;
    };
    let tr = |english, russian| text(language, english, russian);
    let pending = picker.pending();
    let ready = pending.is_none();
    let phase = match status.phase {
        PresentationPhase::Idle => tr("Presentation is off", "Показ выключен"),
        PresentationPhase::Starting => tr("Starting Presentation…", "Запускаем показ…"),
        PresentationPhase::Live => tr("Presentation is live", "Показ работает"),
        PresentationPhase::Neutral => tr(
            "Source unavailable · neutral screen",
            "Источник недоступен · нейтральный экран",
        ),
    };
    let selected = status.source.as_ref().or_else(|| {
        picker
            .sources
            .iter()
            .find(|source| Some(&source.id) == picker.selected.as_ref())
    });
    let mut source = selected.map_or_else(
        || phase.to_owned(),
        |source| format!("{phase} · {} · {}", tr("Source", "Источник"), source.label),
    );
    if status.shows_answer {
        source.push_str(tr(" · Answer layer is visible", " · Слой ответа виден"));
    }
    content
        .child(sharing_text(accessibility, Target::PresentationState, "Freely Presentation", source))
        .child(sharing_text(accessibility, Target::PresentationInstructions,
            tr("Sharing instructions", "Как поделиться окном"), if capture_privacy {
                tr("Privacy also applies to Freely Presentation. Participants may see a blank window. Check their view before presenting.",
                   "Защита действует и на окно Freely Presentation. Участники могут видеть пустое окно. Проверьте показ перед началом.")
            } else {
                tr("Share only Freely Presentation in your meeting app. Your draft and settings stay in the main panel.",
                   "В приложении для встречи делитесь только окном Freely Presentation. Черновик и настройки остаются в основной панели.")
            }.to_owned()))
        .child(
            div().flex().flex_wrap().gap_2()
                .when(picker.can_stop(status), |actions| actions.child(control(
                    cx, accessibility, "presentation-stop", tr("Stop Presentation", "Остановить показ"), true, Action::Stop,
                )))
                .when(picker.can_clear(status), |actions| actions.child(control(
                    cx, accessibility, "presentation-clear-answer", tr("Remove answer layer", "Убрать слой ответа"), false, Action::ClearAnswer,
                )))
                .when(ready && picker.error == Some(PresentationFailure::PermissionRequired), |actions| actions.child(control(
                    cx, accessibility, "presentation-permission", tr("Request screen access", "Запросить доступ к экрану"), false, Action::RequestPermission,
                )))
                .when(ready && can_pick_source(status), |actions| actions.child(control(
                    cx, accessibility, "presentation-refresh", tr("Refresh windows", "Обновить список окон"), false, Action::Refresh,
                )))
                .child(control(cx, accessibility, "presentation-close", tr("Close controls", "Закрыть настройки показа"), false, Action::Close)),
        )
        .when_some(pending, |content, pending| {
            let message = match pending {
                Pending::Sources => tr("Looking for windows…", "Ищем окна…"),
                Pending::Permission => tr("Waiting for screen access…", "Ожидаем разрешение…"),
                Pending::Start => tr("Starting…", "Запускаем…"),
                Pending::Stop => tr("Stopping…", "Останавливаем…"),
                Pending::Approve => tr("Adding the answer layer…", "Добавляем слой ответа…"),
                Pending::Clear => tr("Removing the answer layer…", "Убираем слой ответа…"),
            };
            content.child(sharing_text(accessibility, Target::PresentationNotice,
                "Freely Presentation", message.to_owned()))
        })
        .when_some(picker.error, |content, error| {
            content.child(sharing_text(accessibility, Target::PresentationNotice,
                "Freely Presentation", error_label(error, language).to_owned())
                .text_color(rgb(crate::appearance::colors().danger)))
        })
        .when(ready && can_pick_source(status), |content| {
            content
                .child(tr("Choose an external window", "Выберите окно другого приложения"))
                .when(picker.sources.is_empty() && picker.error.is_none(), |content| {
                    content.child(sharing_text(accessibility, Target::PresentationNotice,
                        "Freely Presentation", tr("No external windows available.", "Нет доступных окон других приложений.").to_owned()))
                })
                .children(picker.sources.iter().enumerate().map(|(index, source)| {
                    let selected = picker.selected.as_ref() == Some(&source.id);
                    div().flex().gap_2().child(control(
                        cx, accessibility, format!("presentation-source-{index}"), source.label.clone(), selected,
                        Action::Select(source.id.clone()),
                    ).flex_1().min_w_0())
                    .when(selected, |row| row.child(control(
                        cx, accessibility, "presentation-start", tr("Start Presentation", "Начать показ"), true,
                        Action::Start(source.id.clone()),
                    ).flex_none()))
                }))
        })
}

pub(super) fn answer_control(
    presentation: &PresentationPicker,
    status: Option<&PresentationStatus>,
    visible_answer_id: Option<&str>,
    language: MeetingLanguage,
    accessibility: Option<&AccessibilityFrame>,
    cx: &Context<PanelView>,
) -> Option<Stateful<Div>> {
    let picker = presentation.state.as_ref()?;
    let id = visible_answer_id.filter(|_| picker.pending.is_none())?;
    Some(control(
        cx,
        accessibility,
        "presentation-approve-answer",
        text(
            language,
            "Show this answer in Presentation",
            "Показать этот ответ в окне презентации",
        ),
        true,
        Action::ApproveAnswer {
            output_revision: status?.output_revision,
            answer_id: id.to_owned(),
        },
    ))
}

fn error_label(error: PresentationFailure, language: MeetingLanguage) -> &'static str {
    let tr = |english, russian| text(language, english, russian);
    match error {
        PresentationFailure::Unavailable => tr("Presentation is unavailable.", "Показ недоступен."),
        PresentationFailure::PermissionRequired => tr(
            "Screen recording permission is required.",
            "Требуется разрешение на запись экрана.",
        ),
        PresentationFailure::SourceUnavailable => tr(
            "The selected window is unavailable. Choose another window.",
            "Выбранное окно недоступно. Выберите другое.",
        ),
        PresentationFailure::Stale => tr(
            "The window or answer changed. Review the current selection.",
            "Окно или ответ изменились. Проверьте текущий выбор.",
        ),
        PresentationFailure::OutputFailed => tr(
            "Could not open Freely Presentation.",
            "Не удалось открыть Freely Presentation.",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(phase: PresentationPhase) -> PresentationStatus {
        PresentationStatus {
            session_id: "meeting-1".into(),
            output_revision: 1,
            phase,
            source: None,
            current_answer_id: Some("reviewed".into()),
            shows_answer: false,
        }
    }

    fn source_reply(request: &PresentationRequest) -> PresentationReply {
        PresentationReply {
            request_id: request.request_id,
            session_id: request.session_id.clone(),
            result: Ok(PresentationData::Sources(vec![
                PresentationSource {
                    id: "window-3".into(),
                    label: "Slides".into(),
                    is_display: false,
                },
                PresentationSource {
                    id: "display-2".into(),
                    label: "Display".into(),
                    is_display: true,
                },
            ])),
        }
    }

    #[test]
    fn stale_lists_cannot_select_or_start_a_source() {
        let status = status(PresentationPhase::Idle);
        let mut picker = PresentationPicker::default();
        let request = picker.action(Action::Open, Some(&status), None).unwrap();
        let mut wrong_session = source_reply(&request);
        wrong_session.session_id = "retired-meeting".into();
        picker.received(wrong_session, Some(&status));
        let mut wrong_id = source_reply(&request);
        wrong_id.request_id += 1;
        picker.received(wrong_id, Some(&status));
        let candidate = "window-3".to_owned();
        picker.action(Action::Select(candidate.clone()), Some(&status), None);
        assert!(picker
            .action(Action::Start(candidate.clone()), Some(&status), None)
            .is_none());

        picker.received(source_reply(&request), Some(&status));
        let display = "display-2".to_owned();
        picker.action(Action::Select(display.clone()), Some(&status), None);
        assert!(picker
            .action(Action::Start(display), Some(&status), None)
            .is_none());
        picker.action(Action::Select(candidate.clone()), Some(&status), None);
        let start = picker
            .action(Action::Start(candidate), Some(&status), None)
            .unwrap();
        assert!(
            matches!(start.action, PresentationAction::Start { source_id, display_crop: None } if source_id == "window-3")
        );
        assert!(matches!(
            picker
                .action(Action::Stop, Some(&status), None)
                .unwrap()
                .action,
            PresentationAction::Stop
        ));
    }

    #[test]
    fn a_delayed_approval_cannot_expose_the_answer_on_a_replacement_output() {
        let mut live = status(PresentationPhase::Live);
        let mut picker = PresentationPicker::default();
        let request = picker.action(Action::Open, Some(&live), None).unwrap();
        picker.received(source_reply(&request), Some(&live));
        let reviewed = Action::ApproveAnswer {
            output_revision: live.output_revision,
            answer_id: "reviewed".into(),
        };
        let crate::Message::Presentation(delayed) =
            crate::native::meeting_accessibility::Choice::from(reviewed).message()
        else {
            panic!("the accessibility button must use the same Presentation action");
        };
        // Even restarting the same window requires a fresh approval.
        live.output_revision += 1;
        assert!(picker
            .action(delayed, Some(&live), Some("reviewed"))
            .is_none());
    }

    #[test]
    fn approval_requires_the_visible_answer_and_close_sends_no_stop() {
        let status = status(PresentationPhase::Live);
        let mut picker = PresentationPicker::default();
        let request = picker.action(Action::Open, Some(&status), None).unwrap();
        picker.received(source_reply(&request), Some(&status));
        let action = Action::ApproveAnswer {
            output_revision: status.output_revision,
            answer_id: "reviewed".into(),
        };
        assert!(picker
            .action(action.clone(), Some(&status), Some("older"))
            .is_none());
        assert!(picker.action(action.clone(), Some(&status), None).is_none());
        assert!(matches!(
            picker.action(action, Some(&status), Some("reviewed")).unwrap().action,
            PresentationAction::ApproveAnswer { output_revision, answer_id }
                if output_revision == status.output_revision && answer_id == "reviewed"
        ));
        assert!(matches!(
            picker
                .action(Action::ClearAnswer, Some(&status), None)
                .unwrap()
                .action,
            PresentationAction::ClearAnswer
        ));
        assert!(picker.action(Action::Close, Some(&status), None).is_none());
        assert!(!picker.is_open());
    }
}
