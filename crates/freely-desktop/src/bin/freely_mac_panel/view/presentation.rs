//! Presentation has two parts. Its page chooses a window and opens only on
//! request. The bar under the answer follows the shared output and stays
//! after the page closes, so showing an answer and stopping never block the
//! answer tools.
mod bar;
mod page;

pub(super) use bar::{others, render as bar, transcript_note};
pub(super) use page::render;

use crate::view::text;
use freely_mac_host::protocol::{
    MeetingLanguage, PresentationAction, PresentationData, PresentationFailure, PresentationPhase,
    PresentationReply, PresentationRequest, PresentationSource, PresentationStatus,
};

#[derive(Clone, PartialEq)]
pub enum Action {
    Open,
    Close,
    Refresh,
    RequestPermission,
    /// Opens Privacy & Security at Screen Recording. Handled by the runtime.
    OpenPrivacySettings,
    Select(String),
    Start(String),
    Stop,
    ApproveAnswer {
        output_revision: u64,
        answer_id: String,
    },
    ClearAnswer,
    DismissError,
}

#[derive(Default)]
pub(crate) struct PresentationPicker {
    next_request: u64,
    /// The controller for this meeting's output. It outlives the sheet.
    state: Option<Picker>,
    /// The page is showing.
    open: bool,
}

struct Picker {
    session_id: String,
    sources: Vec<PresentationSource>,
    selected: Option<String>,
    pending: Option<(u64, Pending)>,
    error: Option<PresentationFailure>,
    /// What failed, and what others saw then.
    failed: Option<(Pending, PresentationStatus)>,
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
    fn new(session_id: String) -> Self {
        Self {
            session_id,
            sources: Vec::new(),
            selected: None,
            pending: None,
            error: None,
            failed: None,
        }
    }

    /// Whether an error speaks of something that is over: another answer is
    /// on screen, or others see something else. A start that failed is news
    /// until it is closed or a start succeeds.
    fn outlived(&self, now: &PresentationStatus) -> bool {
        self.failed.as_ref().is_some_and(|(what, then)| {
            if *what == Pending::Start {
                return now.phase == PresentationPhase::Live;
            }
            then.phase != now.phase
                || (self.error == Some(PresentationFailure::Stale) && then != now)
        })
    }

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
        self.open && self.state.is_some()
    }

    /// Close the page. The window list and a pending permission request
    /// belong to it; a live output keeps its controller.
    pub(crate) fn close(&mut self) {
        self.open = false;
        if let Some(picker) = &mut self.state {
            picker.sources.clear();
            picker.selected = None;
            picker.error = None;
            if matches!(
                picker.pending(),
                Some(Pending::Sources | Pending::Permission)
            ) {
                picker.pending = None;
            }
        }
    }

    pub(crate) fn update_session(&mut self, status: Option<&PresentationStatus>) {
        if self.state.as_ref().is_some_and(|picker| {
            status.map(|status| status.session_id.as_str()) != Some(picker.session_id.as_str())
        }) {
            self.state = None;
            self.open = false;
        }
        if let (Some(picker), Some(status)) = (&mut self.state, status) {
            if picker.outlived(status) {
                picker.error = None;
                picker.failed = None;
            }
        }
    }

    fn controller(&self, status: &PresentationStatus) -> Option<&Picker> {
        self.state
            .as_ref()
            .filter(|picker| picker.session_id == status.session_id)
    }

    /// Stop is offered while an output exists, even with the sheet closed.
    pub(crate) fn can_stop(&self, status: Option<&PresentationStatus>) -> bool {
        status.is_some_and(|status| {
            self.controller(status)
                .map_or(status.phase != PresentationPhase::Idle, |picker| {
                    picker.can_stop(status)
                })
        })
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
        if matches!(action, Action::DismissError) {
            if let Some(picker) = &mut self.state {
                picker.error = None;
            }
            return None;
        }
        let status = status?;
        if self.controller(status).is_none() {
            self.state = Some(Picker::new(status.session_id.clone()));
            self.open = false;
        }
        if matches!(action, Action::Open) {
            if self.open {
                return None;
            }
            self.open = true;
            let picker = self.state.as_mut()?;
            if picker.pending.is_some() {
                return None;
            }
            return self.request(PresentationAction::List, Pending::Sources);
        }
        let open = self.open;
        let picker = self.state.as_mut()?;
        let ready = picker.pending.is_none();
        match action {
            Action::Refresh if ready && open => {
                picker.selected = None;
                picker.sources.clear();
                self.request(PresentationAction::List, Pending::Sources)
            }
            Action::RequestPermission
                if ready
                    && open
                    && picker.error == Some(PresentationFailure::PermissionRequired) =>
            {
                self.request(PresentationAction::RequestPermission, Pending::Permission)
            }
            Action::Select(source_id)
                if ready
                    && open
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
                    && open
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
                picker.failed = status.map(|status| (pending, status.clone()));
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
            ) => {
                // The sheet opened while this command was on its way, so it
                // never listed the windows. List them now rather than say
                // that none are open.
                let list = self.open
                    && picker.sources.is_empty()
                    && picker.error.is_none()
                    && status.is_some_and(can_pick_source);
                if list {
                    return self.request(PresentationAction::List, Pending::Sources);
                }
            }
            _ => picker.error = Some(PresentationFailure::Stale),
        }
        None
    }
}

fn phase_label(phase: PresentationPhase, language: MeetingLanguage) -> &'static str {
    let tr = |english, russian| text(language, english, russian);
    match phase {
        PresentationPhase::Idle => tr("Presentation is off", "Презентация выключена"),
        PresentationPhase::Starting => tr("Starting Presentation…", "Запускаем презентацию…"),
        PresentationPhase::Live => tr("Presentation is on", "Презентация идёт"),
        PresentationPhase::Neutral => tr(
            "The window is gone. Others see an empty page.",
            "Окно закрылось. Участники видят пустую страницу.",
        ),
    }
}

/// What the output shows now, for VoiceOver.
fn state_value(
    picker: Option<&Picker>,
    status: &PresentationStatus,
    language: MeetingLanguage,
) -> String {
    let tr = |english, russian| text(language, english, russian);
    let selected = status.source.as_ref().or_else(|| {
        let picker = picker?;
        picker
            .sources
            .iter()
            .find(|source| Some(&source.id) == picker.selected.as_ref())
    });
    let phase = phase_label(status.phase, language);
    let mut value = selected.map_or_else(
        || phase.to_owned(),
        |source| format!("{phase} · {} · {}", tr("Window", "Окно"), source.label),
    );
    if status.shows_answer {
        value.push_str(tr(" · Shows an answer", " · Показан ответ"));
    }
    value
}

fn pending_label(pending: Pending, language: MeetingLanguage) -> &'static str {
    let tr = |english, russian| text(language, english, russian);
    match pending {
        Pending::Sources => tr("Looking for windows…", "Ищем окна…"),
        Pending::Permission => tr("Waiting for screen access…", "Ждём доступ к экрану…"),
        Pending::Start => tr("Starting Presentation…", "Запускаем презентацию…"),
        Pending::Stop => tr("Stopping Presentation…", "Останавливаем презентацию…"),
        Pending::Approve => tr("Adding the answer…", "Добавляем ответ…"),
        Pending::Clear => tr("Removing the answer…", "Убираем ответ…"),
    }
}

/// The characters of one line of an answer beside a wide picture, and the
/// room for it in quarters of a line, in the first size of the window that
/// others see. Long answers are set in the smallest type.
const OUTPUT_LINE_CHARS: usize = 40;
const OUTPUT_QUARTERS: usize = 86;

/// Whether others may see only the beginning of an answer. Errs toward
/// saying so.
fn overflows_output(answer: &str) -> bool {
    let quarters = |line: &str| match line.trim().chars().count() {
        0 => 2,
        chars => 4 * chars.div_ceil(OUTPUT_LINE_CHARS) + 1,
    };
    answer.lines().map(quarters).sum::<usize>() > OUTPUT_QUARTERS
}

fn error_label(error: PresentationFailure, language: MeetingLanguage) -> &'static str {
    let tr = |english, russian| text(language, english, russian);
    match error {
        PresentationFailure::Unavailable => tr(
            "Presentation didn't work this time. Try again.",
            "Презентация не сработала. Попробуйте ещё раз.",
        ),
        PresentationFailure::PermissionRequired => tr(
            "Freely needs access to your screen.",
            "Freely нужен доступ к экрану.",
        ),
        PresentationFailure::SourceUnavailable => tr(
            "That window is gone. Choose another one.",
            "Этого окна больше нет. Выберите другое.",
        ),
        PresentationFailure::Stale => tr(
            "The window or the answer has changed. Check it and try again.",
            "Окно или ответ изменились. Проверьте и повторите.",
        ),
        PresentationFailure::OutputFailed => tr(
            "The Freely Presentation window didn't open. Try again.",
            "Окно Freely Presentation не открылось. Попробуйте ещё раз.",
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
    fn a_start_that_fails_behind_a_closed_page_stays_until_it_is_seen() {
        let idle = status(PresentationPhase::Idle);
        let mut picker = PresentationPicker::default();
        let list = picker.action(Action::Open, Some(&idle), None).unwrap();
        picker.received(source_reply(&list), Some(&idle));
        picker.action(Action::Select("window-3".into()), Some(&idle), None);
        let start = picker
            .action(Action::Start("window-3".into()), Some(&idle), None)
            .unwrap();
        picker.action(Action::Close, Some(&idle), None);
        picker.received(
            PresentationReply {
                request_id: start.request_id,
                session_id: start.session_id,
                result: Err(PresentationFailure::OutputFailed),
            },
            Some(&status(PresentationPhase::Starting)),
        );
        let error = |picker: &PresentationPicker| picker.state.as_ref().unwrap().error;
        picker.update_session(Some(&idle));
        assert_eq!(error(&picker), Some(PresentationFailure::OutputFailed));
        picker.action(Action::DismissError, Some(&idle), None);
        assert_eq!(error(&picker), None);
    }

    #[test]
    fn an_error_about_an_answer_ends_with_that_answer() {
        let live = status(PresentationPhase::Live);
        let mut picker = PresentationPicker::default();
        let approve = Action::ApproveAnswer {
            output_revision: 1,
            answer_id: "reviewed".into(),
        };
        let fail = |picker: &mut PresentationPicker, failure| {
            let request = picker
                .action(approve.clone(), Some(&live), Some("reviewed"))
                .unwrap();
            let reply = PresentationReply {
                request_id: request.request_id,
                session_id: request.session_id,
                result: Err(failure),
            };
            picker.received(reply, Some(&live));
        };
        let error = |picker: &PresentationPicker| picker.state.as_ref().unwrap().error;
        fail(&mut picker, PresentationFailure::Stale);
        picker.update_session(Some(&live));
        assert_eq!(error(&picker), Some(PresentationFailure::Stale));
        let next = PresentationStatus {
            current_answer_id: Some("newer".into()),
            ..live.clone()
        };
        picker.update_session(Some(&next));
        assert_eq!(error(&picker), None);
        // Any other error lasts as long as this output.
        fail(&mut picker, PresentationFailure::Unavailable);
        picker.update_session(Some(&next));
        assert_eq!(error(&picker), Some(PresentationFailure::Unavailable));
        picker.update_session(Some(&status(PresentationPhase::Idle)));
        assert_eq!(error(&picker), None);
    }

    #[test]
    fn long_answers_are_flagged_before_others_see_them() {
        assert!(!overflows_output("Short answer."));
        assert!(!overflows_output(&"word ".repeat(120)));
        assert!(overflows_output(&"word ".repeat(200)));
        assert!(overflows_output(&"a point\n".repeat(20)));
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

    #[test]
    fn closing_the_sheet_keeps_stop_and_the_answer_commands_for_a_live_output() {
        let live = status(PresentationPhase::Live);
        let mut picker = PresentationPicker::default();
        // A panel that reopened during a live output can still stop it.
        assert!(picker.can_stop(Some(&live)));
        let request = picker.action(Action::Open, Some(&live), None).unwrap();
        picker.received(source_reply(&request), Some(&live));
        assert!(picker.action(Action::Close, Some(&live), None).is_none());
        assert!(!picker.is_open());
        // The window list belongs to the sheet.
        picker.action(Action::Select("window-3".into()), Some(&live), None);
        assert!(picker
            .action(Action::Start("window-3".into()), Some(&live), None)
            .is_none());
        assert!(picker.action(Action::Refresh, Some(&live), None).is_none());
        let approve = Action::ApproveAnswer {
            output_revision: live.output_revision,
            answer_id: "reviewed".into(),
        };
        assert!(matches!(
            picker
                .action(approve, Some(&live), Some("reviewed"))
                .unwrap()
                .action,
            PresentationAction::ApproveAnswer { .. }
        ));
        assert!(!picker.can_stop(Some(&status(PresentationPhase::Idle))));
        // Reopening lists the windows again once nothing is pending.
        let mut fresh = PresentationPicker::default();
        let stop = fresh.action(Action::Stop, Some(&live), None).unwrap();
        assert!(matches!(stop.action, PresentationAction::Stop));
        assert!(fresh.action(Action::Open, Some(&live), None).is_none());
        assert!(fresh.is_open());
        // Once the output stops, the open sheet lists the windows instead
        // of saying that none are open.
        let stopped = status(PresentationPhase::Idle);
        let list = fresh
            .received(
                PresentationReply {
                    request_id: stop.request_id,
                    session_id: stop.session_id.clone(),
                    result: Ok(PresentationData::Accepted),
                },
                Some(&stopped),
            )
            .expect("the open sheet lists the windows");
        assert!(matches!(list.action, PresentationAction::List));
        fresh.update_session(None);
        assert!(!fresh.is_open() && !fresh.can_stop(None));
    }
}
