//! Messages between the composer and the view row: confirmations, failures
//! and notices. They take room from the answer and never move the composer,
//! and one shows at a time, so the page always keeps its place.
use super::super::notices::waiting_words;
use super::super::reading::failure_title;
use super::super::session::{
    error_key, reply_problem, session_problem, MessageTurn, SessionProblem,
};
use super::super::{presentation, screen_context, DiagnosticsOrigin, PanelView};
use super::answer::TEXT;
use super::measure::{labelled_width, text_width, SEMIBOLD};
use super::sheet::Sheet;
use crate::appearance::{theme, PANEL_GAP, PANEL_INSET};
use crate::native::meeting_accessibility::{
    AnswerControl, Frame as AccessibilityFrame, MeetingPanelControl, Target,
};
use crate::preparation::page::{self, Fit, Water};
use crate::view::{text, MeetingUiAction};
use freely_desktop::icons::{icon_sized, Icon};
use freely_desktop::kit::{self, Role, Size};
use freely_desktop::page::joined;
use freely_desktop::prose;
use freely_desktop::theme::{space, text as type_scale, Tone};
use freely_mac_host::protocol::{
    AudioSourceActivity, MeetingAudioAction, MeetingAudioSource, MeetingLanguage, Route,
    SessionSnapshot,
};
use gpui::{
    div, prelude::*, px, rems, rgb, AnyElement, Context, Div, FontWeight, HighlightStyle, Pixels,
    Stateful,
};

/// Why the page asks about the sound of the call. Silence after the call was
/// heard is fine and says nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::view) enum CallAudio {
    /// Nothing arrives at all.
    Missing,
    /// Sound arrives and all of it is silence. Nobody may have spoken yet,
    /// and without access to the sound it looks the same.
    Silent,
    /// The call was heard, and then nothing of it for a good while.
    Gone,
}

impl CallAudio {
    /// How long a call may be silent before the page mentions access.
    const PATIENCE: u64 = 20;

    fn of(session: &SessionSnapshot) -> Option<Self> {
        match session.system_audio_activity {
            AudioSourceActivity::NoAudio => Some(Self::Missing),
            _ if session.elapsed_seconds >= Self::PATIENCE => Some(Self::Silent),
            _ => None,
        }
    }

    pub(super) fn words(self, language: MeetingLanguage) -> (&'static str, &'static str) {
        let tr = |en, ru| text(language, en, ru);
        match self {
            Self::Missing => (
                tr("No call audio yet", "Звука встречи пока нет"),
                tr(
                    "If you hear the call, check Freely's screen and system audio recording access in Privacy & Security.",
                    "Слышите собеседника? Проверьте доступ Freely к записи экрана и системного звука в разделе «Конфиденциальность и безопасность».",
                ),
            ),
            Self::Silent => (
                tr("The call is silent so far", "Во встрече пока тишина"),
                tr(
                    "If you already hear someone, check Freely's access to system audio.",
                    "Если кого-то слышно, проверьте доступ Freely к системному звуку.",
                ),
            ),
            Self::Gone => (
                tr("Nothing from the call for a while", "Звука встречи давно нет"),
                tr(
                    "If the others are talking, check where the call plays.",
                    "Если собеседники говорят, проверьте, где звучит встреча.",
                ),
            ),
        }
    }
}

/// The height of a window that has no room for a banner and the page under
/// it, in points at 100% text size.
const LOW: f32 = 500.;

/// What stands between the composer and the view row.
pub(super) struct Messages {
    pub(super) items: Vec<AnyElement>,
    /// About how much room it takes, in points at 100% text size.
    pub(super) height: f32,
}

impl Messages {
    pub(super) fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// A line of its own, with the gap under it.
const NOTE: f32 = 40.;

/// Everything there is to say, the most serious first: the reply to what was
/// just pressed, then what keeps the meeting from being heard, then news.
#[derive(Default)]
struct Queue {
    /// One of these shows, and a count leads to the others.
    told: Vec<(&'static str, AnyElement, f32)>,
    /// Lasting states with a switch of their own, such as automatic screen
    /// context. They never wait.
    states: Vec<AnyElement>,
}

impl Queue {
    fn tell(&mut self, key: &'static str, height: f32, message: impl IntoElement) {
        self.told.push((key, message.into_any_element(), height));
    }

    /// A question that the person raised goes before everything: what it asks
    /// about goes on until it is answered.
    fn ask(&mut self, key: &'static str, height: f32, question: impl IntoElement) {
        self.told
            .insert(0, (key, question.into_any_element(), height));
    }

    /// A condition and no news: it gives way to every message, and the count
    /// leaves it out.
    fn remark(&mut self, key: &'static str, height: f32, remark: impl IntoElement) {
        if self.told.is_empty() {
            self.tell(key, height, remark);
        }
    }

    fn state(&mut self, line: Option<impl IntoElement>) {
        self.states.extend(line.map(IntoElement::into_any_element));
    }
}

/// Which message shows, and the turn that shows the one after it.
fn turns(keys: &[&'static str], asked: Option<MessageTurn>) -> Option<(usize, MessageTurn)> {
    let first = *keys.first()?;
    let shown = asked
        .filter(|turn| turn.first == first)
        .and_then(|turn| keys.iter().position(|key| *key == turn.shown))
        .unwrap_or(0);
    let next = MessageTurn {
        first,
        shown: keys[(shown + 1) % keys.len()],
    };
    Some((shown, next))
}

/// The room for the words and the buttons of a banner: without the panel's
/// inset, its own padding and edge, its disc and the gap after it.
fn banner_room(width: f32, scale: f32) -> f32 {
    width - 2. * (PANEL_INSET + space::L + 1.) - 1.5 * 16. * scale - (space::M + 2.)
}

/// About how tall a banner is with the gap under it, in points at 100% text
/// size: its title, the lines of its body and its rows of buttons.
fn banner_height(body: &str, buttons: usize, width: f32, scale: f32) -> f32 {
    let lines = (text_width(body, 16. * scale) / banner_room(width, scale))
        .ceil()
        .max(1.);
    let edges = 2. * (space::M + 3.) + PANEL_GAP;
    let rows = buttons as f32;
    edges / scale + 21. * (1. + lines) + space::XS + rows * (26. + space::M)
}

/// A short message, as a line on the open sky.
pub(in crate::view) fn note(
    tone: Tone,
    title: &str,
    body: &str,
    action: Option<impl IntoElement>,
    dismiss: Option<impl IntoElement>,
) -> Div {
    let theme = theme();
    let p = theme.palette;
    let (glyph, color) = match tone {
        Tone::Danger => (Icon::Error, p.danger),
        Tone::Warning => (Icon::Warning, p.warning),
        _ => (Icon::Info, p.accent),
    };
    let words = prose::styled(
        joined(title, body),
        [(
            0..title.len() + 1,
            HighlightStyle {
                color: Some(rgb(p.ink).into()),
                font_weight: Some(FontWeight::SEMIBOLD),
                ..Default::default()
            },
        )],
    );
    div()
        .flex()
        .items_start()
        .gap(px(space::M))
        .pl(px(TEXT))
        .text_size(type_scale::body())
        .line_height(rems(1.25))
        .text_color(rgb(p.muted))
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .h(Size::Small.height())
                .child(icon_sized(glyph, rems(1.)).text_color(rgb(color))),
        )
        .child(div().flex_1().min_w_0().py(rems(0.1875)).child(words))
        .children(action.map(|action| div().flex_none().child(action)))
        .children(dismiss.map(|dismiss| div().flex_none().child(dismiss)))
}

const CANCEL_STOP: &str = "freely-meeting-cancel-stop-cloud-audio";

/// What stopping cloud audio asks and means, and its two answers.
pub(super) struct StopQuestion {
    question: String,
    /// The same without the service, for a page with room for one line.
    brief: &'static str,
    body: &'static str,
    stop: &'static str,
    short: &'static str,
    cancel: &'static str,
    control: MeetingPanelControl,
}

impl StopQuestion {
    /// The word on its button in a banner, and whether both stand in one row.
    fn buttons(&self, width: f32, scale: f32) -> (&'static str, bool) {
        let one_row = |word| stand_beside(width, scale, [(word, false), (self.cancel, false)]);
        let word = if one_row(self.stop) {
            self.stop
        } else {
            self.short
        };
        (word, one_row(word))
    }

    /// The height of its banner, in points at 100% text size.
    pub(super) fn height(&self, width: f32, scale: f32) -> f32 {
        let (_, beside) = self.buttons(width, scale);
        banner_height(self.body, if beside { 1 } else { 2 }, width, scale)
    }

    /// VoiceOver hears the question and its consequence as it appears,
    /// politely, as Narrator does on Windows. The node is named by the
    /// question and reads the consequence as its text, so neither is spoken
    /// twice.
    fn marker(&self, frame: Option<&AccessibilityFrame>) -> Option<impl IntoElement + use<>> {
        let (question, body) = (self.question.clone(), self.body.to_owned());
        frame.map(|frame| frame.marker(Target::StopCloudQuestion, question, Some(body)))
    }
}

/// Whether the two buttons of a banner fit beside each other. Each has its
/// label and may have an icon.
fn stand_beside(width: f32, scale: f32, words: [(&str, bool); 2]) -> bool {
    let rem = 16. * scale;
    let [first, second] = words.map(|(label, icon)| labelled_width(label, rem, icon));
    first + space::M + second <= banner_room(width, scale)
}

/// The buttons of a banner, beside or above each other. The banner itself
/// would wrap them, and then stand as tall as if they always did.
fn buttons(beside: bool) -> Div {
    div()
        .flex()
        .items_start()
        .gap(px(space::M))
        .when(!beside, |buttons| buttons.flex_col())
}

/// The accessibility node for a message about the meeting, and its name. A
/// failure interrupts VoiceOver. A pause, or a request that has to wait, is
/// not an error: it is not called one and waits its turn.
fn message_node(tone: Tone) -> (Target, (&'static str, &'static str)) {
    match tone {
        Tone::Danger => (Target::MeetingError, ("Meeting error", "Ошибка встречи")),
        _ => (
            Target::MeetingMessage,
            ("Meeting message", "Сообщение о встрече"),
        ),
    }
}

impl PanelView {
    /// Messages under the composer: confirmations, failures and notices.
    /// `notices` are those of the panel itself. `asks` says that the question
    /// about cloud audio has its place here and not on a page of its own.
    pub(super) fn messages(
        &self,
        notices: Option<Div>,
        asks: bool,
        language: MeetingLanguage,
        width: Pixels,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Messages {
        let mut queue = Queue::default();
        let scale = self.text_scale();
        if let Some(notices) = notices {
            queue.tell("panel", banner_height("", 1, width.into(), 1.), notices);
        }
        self.reply_messages(&mut queue, language, width, frame, cx);
        self.audio_messages(&mut queue, language, width, frame, cx);
        // Hide turned automatic screen context off: said once, until
        // dismissed or the picker opens again.
        if let Some(ended) = screen_context::hidden_note(self, language, frame, cx) {
            queue.tell("screen-ended", NOTE, ended);
        }
        if self.has_diagnostics_feedback()
            && self.diagnostics_owner(DiagnosticsOrigin::Primary).is_some()
        {
            let report = self.diagnostics_controls(language, DiagnosticsOrigin::Primary, frame, cx);
            queue.tell(
                "diagnostics",
                banner_height("", 1, width.into(), 1.),
                report,
            );
        }
        if let Some(asked) = self.stop_cloud_question(language).filter(|_| asks) {
            let height = asked.height(width.into(), scale);
            queue.ask(
                "stop-cloud",
                height,
                self.asked_here(asked, width, frame, cx),
            );
        }
        if self.capture_privacy && !self.meeting_ui.capture_note_read {
            let dismiss = self.dismiss_message(
                "dismiss-capture-note",
                "freely-meeting-dismiss-capture-note",
                text(language, "Dismiss", "Закрыть"),
                MeetingUiAction::DismissCaptureNote,
                frame,
                cx,
            );
            queue.remark("privacy", NOTE + 20., self.capture_note(dismiss, frame));
        }

        // Automatic screen context is on, or on its way off.
        queue.state(screen_context::automatic_note(self, language, frame, cx));
        // The bar under the answer shows what Presentation does, so this line
        // stands in for it only on the Transcript.
        let answer_on_screen = matches!(self.route, Route::Answer)
            && !self.session.transcription_only
            && !self.screen_picker.is_open();
        if !answer_on_screen {
            queue.state(presentation::transcript_note(self, language, frame, cx));
        }
        self.one_message(queue, language, frame, cx)
    }

    /// The message whose turn it is, a count of the others, and the states.
    fn one_message(
        &self,
        queue: Queue,
        language: MeetingLanguage,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Messages {
        let keys: Vec<&'static str> = queue.told.iter().map(|(key, ..)| *key).collect();
        let mut items = Vec::new();
        let mut height = 0.;
        if let Some((shown, next)) = turns(&keys, self.meeting_ui.message) {
            if let Some((_, message, takes)) = queue.told.into_iter().nth(shown) {
                items.push(message);
                height += takes;
            }
            if keys.len() > 1 {
                let words = waiting_words(keys.len() - 1, language);
                let more = self.bind_choice(
                    kit::button("next-message", words.clone())
                        .role(Role::Quiet)
                        .size(Size::Small)
                        .trailing(Icon::ChevronRight)
                        .build(theme()),
                    "freely-meeting-next-message",
                    &words,
                    MeetingUiAction::ShowMessage(next),
                    frame,
                    cx,
                );
                items.push(div().flex().justify_end().child(more).into_any_element());
                height += NOTE;
            }
        }
        height += NOTE * queue.states.len() as f32;
        items.extend(queue.states);
        Messages { items, height }
    }

    /// The accessibility node over a message. One message shows at a time,
    /// so the node is free for it.
    fn spoken_message(
        &self,
        message: Div,
        tone: Tone,
        spoken: String,
        language: MeetingLanguage,
        frame: Option<&AccessibilityFrame>,
    ) -> Div {
        message.relative().when_some(frame, |message, frame| {
            let (target, (en, ru)) = message_node(tone);
            message.child(frame.marker(target, text(language, en, ru).into(), Some(spoken)))
        })
    }

    fn dismiss_message(
        &self,
        id: &'static str,
        name: &'static str,
        label: &'static str,
        action: MeetingUiAction,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        self.bind_choice(
            kit::icon_button(id, Icon::Close)
                .size(Size::Small)
                .build(theme())
                .tooltip(kit::tooltip(theme(), label)),
            name,
            label,
            action,
            frame,
            cx,
        )
    }

    /// The question before cloud audio stops for good.
    pub(super) fn stop_cloud_question(&self, language: MeetingLanguage) -> Option<StopQuestion> {
        let tr = |en, ru| text(language, en, ru);
        if !self.meeting_ui.confirm_stop_cloud {
            return None;
        }
        let control = self.meeting_audio_control(MeetingAudioAction::RevokeCloudSpeech)?;
        let question = match (self.cloud_provider(), language) {
            (Some(provider), MeetingLanguage::English) => {
                format!("Stop sending audio to {provider}?")
            }
            (Some(provider), MeetingLanguage::Russian) => {
                format!("Остановить отправку звука в {provider}?")
            }
            (None, _) => tr(
                "Stop sending audio for cloud transcription?",
                "Остановить отправку звука для облачной расшифровки?",
            )
            .to_owned(),
        };
        let body = tr(
            "Transcription stops for this meeting. You can still ask about what was said. To transcribe again, start a new meeting.",
            "Расшифровка этой встречи остановится. Спрашивать о сказанном можно и дальше. Чтобы снова расшифровывать, начните новую встречу.",
        );
        Some(StopQuestion {
            question,
            brief: tr("Stop sending audio?", "Остановить отправку звука?"),
            body,
            stop: tr("Stop sending audio", "Остановить отправку звука"),
            // The question over it says of what. The button's name says it
            // too.
            short: tr("Stop", "Остановить"),
            cancel: tr("Cancel", "Отмена"),
            control: MeetingPanelControl::Audio(control),
        })
    }

    /// The question over the page.
    fn asked_here(
        &self,
        asked: StopQuestion,
        width: Pixels,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Div {
        let theme = theme();
        let (word, beside) = asked.buttons(width.into(), self.text_scale());
        let stop = self.bind_control(
            kit::button("speech-revoke", word)
                .role(Role::Destructive)
                .size(Size::Small)
                .build(theme),
            asked.stop,
            Ok(asked.control),
            frame,
            cx,
        );
        let cancel = self.bind_choice(
            kit::button("speech-revoke-cancel", asked.cancel)
                .role(Role::Quiet)
                .size(Size::Small)
                .build(theme),
            CANCEL_STOP,
            asked.cancel,
            MeetingUiAction::CancelStopCloudAudio,
            frame,
            cx,
        );
        let banner = kit::banner(Tone::Warning, asked.question.clone())
            .body(asked.body)
            .action(buttons(beside).child(stop).child(cancel))
            .build(theme);
        div().relative().children(asked.marker(frame)).child(banner)
    }

    /// The question as a page of its own, with its two answers in the water,
    /// where a banner would not show whole.
    pub(super) fn stop_cloud_page(
        &self,
        asked: StopQuestion,
        width: Pixels,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Sheet {
        let line = SEMIBOLD * text_width(&asked.question, 16. * self.text_scale());
        let whole = line <= f32::from(width) - 2. * (PANEL_INSET + TEXT);
        let stop = kit::button("speech-revoke", asked.stop)
            .role(Role::Destructive)
            .size(Size::Large)
            .build(theme());
        let stop = self.bind_control(stop, asked.stop, Ok(asked.control), frame, cx);
        let cancel = self.bind_choice(
            page::way_back(CANCEL_STOP, asked.cancel, false),
            CANCEL_STOP,
            asked.cancel,
            MeetingUiAction::CancelStopCloudAudio,
            frame,
            cx,
        );
        Sheet {
            marker: asked.marker(frame).map(IntoElement::into_any_element),
            title: if whole {
                asked.question.into()
            } else {
                asked.brief.into()
            },
            blocked: false,
            scroll: self.meeting_ui.stop_cloud_scroll.clone(),
            body: page::sentence(asked.body),
            water: Water::default().lead(Some(cancel)).primary(Some(page::snug(
                stop,
                asked.stop,
                Fit::Primary,
            ))),
        }
    }

    /// Why what was just asked for got no answer.
    fn reply_messages(
        &self,
        queue: &mut Queue,
        language: MeetingLanguage,
        width: Pixels,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) {
        let theme = theme();
        let scale = self.text_scale();
        let low = self.page.height < LOW * scale;
        let tr = |en, ru| text(language, en, ru);
        let close = tr("Dismiss", "Закрыть");
        if self.meeting_ui.draft_feedback && !self.session.transcription_only {
            let body = match (self.hint_keys(), language) {
                (Some(keys), MeetingLanguage::English) => {
                    format!("Or press {keys} for a hint about the latest conversation.")
                }
                (Some(keys), MeetingLanguage::Russian) => {
                    format!("Или нажмите {keys}, чтобы получить подсказку по последним репликам.")
                }
                (None, _) => tr(
                    "Or choose Hint for help with the latest conversation.",
                    "Или выберите «Подсказать», чтобы получить помощь по последним репликам.",
                )
                .to_owned(),
            };
            let title = tr("Type a question first", "Сначала введите вопрос");
            let spoken = joined(title, &body);
            let dismiss = self.dismiss_message(
                "dismiss-draft-feedback",
                "freely-meeting-dismiss-draft-feedback",
                close,
                MeetingUiAction::DismissDraftFeedback,
                frame,
                cx,
            );
            let line = note(Tone::Accent, title, &body, None::<Div>, Some(dismiss));
            queue.tell(
                "empty-question",
                NOTE,
                self.spoken_message(line, Tone::Accent, spoken, language, frame),
            );
        }

        // A sheet in the answer's place hides the page, so the message
        // explains the failure then.
        let page_shows_failure = self.answer_tab_selected() && !self.session.answer_controls.frozen;
        let problem = reply_problem(&self.session);
        let mut retry = None;
        let notice = match problem {
            // A pinned answer says under itself what became of the next one.
            Some(SessionProblem::Answer(_))
                if self.answer_tab_selected() && self.session.answer_controls.frozen =>
            {
                None
            }
            Some(SessionProblem::Answer(error)) if !page_shows_failure => {
                retry = self.retry();
                let kept = !self.session.answer.trim().is_empty();
                let words = freely_desktop::answer_actions::failure_text(
                    error,
                    language == MeetingLanguage::Russian,
                );
                let words = if self.waits_to_retry() {
                    let resume = tr(
                        "Resume the meeting to try again.",
                        "Продолжите встречу, чтобы повторить.",
                    );
                    format!("{words} {resume}")
                } else {
                    words
                };
                Some((Tone::Danger, failure_title(kept, language), Some(words)))
            }
            Some(SessionProblem::NotEnoughContext) => Some((
                Tone::Accent,
                tr("Not enough conversation yet", "Пока мало реплик"),
                Some(
                    tr(
                        "Wait for a few finished lines, then try again.",
                        "Дождитесь нескольких законченных реплик и повторите.",
                    )
                    .to_owned(),
                ),
            )),
            Some(SessionProblem::NeedsQuestion) => Some((
                Tone::Accent,
                tr("Type a question first", "Сначала введите вопрос"),
                Some(
                    tr(
                        "Or wait until there is conversation to answer.",
                        "Или дождитесь реплик, на которые можно ответить.",
                    )
                    .to_owned(),
                ),
            )),
            Some(SessionProblem::Other(error)) => Some((
                Tone::Danger,
                tr("Something went wrong", "Что-то пошло не так"),
                Some(error.to_owned()),
            )),
            _ => None,
        };
        let dismissed = self.meeting_ui.error_dismissed(&self.session);
        if let Some((tone, title, body)) = notice.filter(|_| !dismissed) {
            // VoiceOver reads the words on screen, in their language.
            let spoken = match &body {
                Some(body) => joined(title, body),
                None => title.to_owned(),
            };
            let dismiss = self.dismiss_message(
                "dismiss-error",
                "freely-meeting-dismiss-error",
                close,
                MeetingUiAction::DismissError(error_key(&self.session)),
                frame,
                cx,
            );
            let marked = |message: Div| self.spoken_message(message, tone, spoken, language, frame);
            let retry = retry.map(|retry| {
                let label = tr("Try again", "Повторить");
                let control = AnswerControl::Retry(retry);
                kit::button("message-retry-answer", label)
                    .role(Role::Secondary)
                    .raised()
                    .size(Size::Small)
                    .icon(Icon::Retry)
                    .build(theme)
                    .relative()
                    .on_click(cx.listener(move |view, _, _, _| {
                        let _ = view.send.send(control.message());
                    }))
                    .when_some(frame, |button, frame| {
                        button.child(frame.answer_marker(label, control))
                    })
            });
            match body {
                // A low window keeps its last lines for the transcript.
                Some(body) if tone != Tone::Danger || low => {
                    let line = note(tone, title, &body, retry, Some(dismiss));
                    queue.tell("reply", NOTE, marked(line));
                }
                body => {
                    let rows = usize::from(retry.is_some());
                    let height =
                        banner_height(body.as_deref().unwrap_or(""), rows, width.into(), scale);
                    let mut banner = kit::banner(tone, title).body_when(body).dismiss(dismiss);
                    if let Some(retry) = retry {
                        banner = banner.action(retry);
                    }
                    queue.tell("reply", height, marked(banner.build(theme)));
                }
            }
        }
    }

    /// What keeps the meeting from being heard.
    fn audio_messages(
        &self,
        queue: &mut Queue,
        language: MeetingLanguage,
        width: Pixels,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) {
        let theme = theme();
        let scale = self.text_scale();
        let low = self.page.height < LOW * scale;
        let tr = |en, ru| text(language, en, ru);
        if self.session.cloud_speech_revoked {
            // The same words as the header and the menu bar. Ending is the
            // only way forward, so the banner offers it.
            let end = tr("End meeting…", "Завершить встречу…");
            let end_button = self.can_confirm_end().then(|| {
                self.bind_choice(
                    kit::button("banner-end-meeting", end)
                        .role(Role::Secondary)
                        .raised()
                        .size(Size::Small)
                        .build(theme),
                    "freely-meeting-banner-end",
                    end,
                    MeetingUiAction::ReviewEnd,
                    frame,
                    cx,
                )
            });
            let title = tr("Cloud audio stopped", "Отправка звука остановлена");
            let body = if self.session.transcription_only {
                tr(
                    "Freely no longer hears this meeting. Its transcript is kept. Start a new meeting to listen again.",
                    "Freely больше не слышит эту встречу. Транскрипт сохранён. Чтобы снова слушать, начните новую встречу.",
                )
            } else {
                tr(
                    "Freely no longer hears this meeting. You can still ask about what was said. Start a new meeting to listen again.",
                    "Freely больше не слышит эту встречу. О том, что уже сказано, можно спрашивать. Чтобы снова слушать, начните новую встречу.",
                )
            };
            if low {
                // End stands in the footer of the same small page.
                let line = note(Tone::Warning, title, body, None::<Div>, None::<Div>);
                queue.tell("revoked", NOTE, line);
            } else {
                let mut banner = kit::banner(Tone::Warning, title).body(body);
                if let Some(button) = end_button {
                    banner = banner.action(button);
                }
                let height = banner_height(body, 1, width.into(), scale);
                queue.tell("revoked", height, banner.build(theme));
            }
        }

        if session_problem(&self.session) == Some(SessionProblem::SystemPause) {
            let body = tr(
                "Nothing was captured while paused. Resume when you are ready.",
                "Во время паузы звук не записывался. Продолжите, когда будете готовы.",
            );
            let title = tr(
                "Paused for sleep or screen lock",
                "Пауза из-за сна или блокировки экрана",
            );
            let spoken = joined(title, body);
            let marked =
                |message: Div| self.spoken_message(message, Tone::Warning, spoken, language, frame);
            // Resume is the large button in the water.
            if low {
                let line = note(Tone::Warning, title, body, None::<Div>, None::<Div>);
                queue.tell("paused", NOTE, marked(line));
            } else {
                let banner = kit::banner(Tone::Warning, title).body(body);
                let height = banner_height(body, 0, width.into(), scale);
                queue.tell("paused", height, marked(banner.build(theme)));
            }
        }

        if let Some(stopped) = self
            .stopped_audio(language)
            .filter(|_| !self.stopped_audio_put_aside())
        {
            let both = self.failed_sources().len() > 1;
            let again = tr("Try again", "Повторить");
            let retry = self.retry_stopped_audio().map(|control| {
                self.bind_control(
                    kit::button("retry-stopped-audio", again)
                        .role(Role::Secondary)
                        .raised()
                        .size(Size::Small)
                        .icon(Icon::Retry)
                        .build(theme),
                    again,
                    Ok(control),
                    frame,
                    cx,
                )
            });
            let open = tr("Open System Settings", "Открыть Системные настройки");
            let beside =
                retry.is_some() && stand_beside(width.into(), scale, [(again, true), (open, true)]);
            let settings = stopped.settings.map(|source| {
                let id = match source {
                    MeetingAudioSource::Microphone => "freely-meeting-open-microphone-settings",
                    MeetingAudioSource::SystemAudio => "freely-meeting-open-system-audio-settings",
                };
                self.bind_choice(
                    if low {
                        kit::icon_button(id, Icon::External)
                            .size(Size::Small)
                            .build(theme)
                            .tooltip(kit::tooltip(theme, open))
                    } else {
                        let button = kit::button(id, open)
                            .role(Role::Quiet)
                            .size(Size::Small)
                            .trailing(Icon::External);
                        if beside { button } else { button.hangs() }.build(theme)
                    },
                    id,
                    open,
                    MeetingUiAction::OpenPrivacySettings(source),
                    frame,
                    cx,
                )
            });
            // The footer keeps the mark and its way back.
            let aside = match self.failed_sources()[..] {
                [MeetingAudioSource::Microphone] => {
                    tr("Go on without the microphone", "Продолжить без микрофона")
                }
                [MeetingAudioSource::SystemAudio] => tr(
                    "Go on without the meeting audio",
                    "Продолжить без звука встречи",
                ),
                _ => tr("Dismiss", "Закрыть"),
            };
            let dismiss = self.dismiss_message(
                "dismiss-stopped-audio",
                "freely-meeting-dismiss-stopped-audio",
                aside,
                MeetingUiAction::GoOnWithoutStopped(self.audio_retry_revision),
                frame,
                cx,
            );
            let spoken = joined(stopped.title, stopped.line);
            // It is as amber as its mark in the footer, and still interrupts
            // VoiceOver: from now on words are lost.
            let marked =
                |message: Div| self.spoken_message(message, Tone::Danger, spoken, language, frame);
            // A second side that stops is news, also to someone who had
            // turned to another message.
            let key = if both { "stopped-both" } else { "stopped" };
            // A low window keeps the view row and the page in sight. It says
            // what happened beside the buttons.
            if low {
                let fixes = buttons(true).children(retry).children(settings);
                let row = note(
                    Tone::Warning,
                    stopped.title,
                    stopped.line,
                    Some(fixes),
                    Some(dismiss),
                );
                queue.tell(key, NOTE, marked(row));
            } else {
                let both = retry.is_some() && settings.is_some();
                let rows = if both && !beside { 2 } else { 1 };
                let height = banner_height(stopped.line, rows, width.into(), scale);
                let mut banner = kit::banner(Tone::Warning, stopped.title)
                    .body(stopped.line)
                    .dismiss(dismiss);
                if retry.is_some() || settings.is_some() {
                    banner = banner.action(buttons(beside).children(retry).children(settings));
                }
                queue.tell(key, height, marked(banner.build(theme)));
            }
        }

        // An empty page says this itself, in the middle and with its fix.
        if let Some(state) = self.call_audio().filter(|_| !self.page_is_quiet()) {
            let (title, body) = state.words(language);
            // It stands alone under the words of a banner.
            let alone = state == CallAudio::Missing;
            let settings =
                self.call_audio_settings(Role::Quiet, Size::Small, alone, language, frame, cx);
            match state {
                CallAudio::Missing => queue.tell(
                    "no-call-audio",
                    banner_height(body, 1, width.into(), scale),
                    kit::banner(Tone::Warning, title)
                        .body(body)
                        .action(settings)
                        .build(theme),
                ),
                CallAudio::Silent => {
                    let words = note(Tone::Accent, title, body, Some(settings), None::<Div>);
                    queue.tell("silent-call", NOTE, words)
                }
                // Access was fine all along, so there is nothing to open.
                CallAudio::Gone => queue.tell(
                    "call-went-silent",
                    NOTE,
                    note(Tone::Accent, title, body, None::<Div>, None::<Div>),
                ),
            }
        }
    }

    /// The sound of the call that has not arrived, if no failure explains it.
    pub(in crate::view) fn call_audio(&self) -> Option<CallAudio> {
        let explained = self
            .failed_sources()
            .contains(&MeetingAudioSource::SystemAudio);
        if explained {
            None
        } else if self.waiting_for_call() {
            CallAudio::of(&self.session)
        } else {
            self.call_went_silent().then_some(CallAudio::Gone)
        }
    }

    /// Opens the access that call audio needs.
    pub(super) fn call_audio_settings(
        &self,
        role: Role,
        size: Size,
        hangs: bool,
        language: MeetingLanguage,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let open = text(
            language,
            "Open System Settings",
            "Открыть Системные настройки",
        );
        let id = "freely-meeting-open-system-audio-settings";
        let button = kit::button(id, open)
            .role(role)
            .size(size)
            .trailing(Icon::External);
        self.bind_choice(
            if hangs { button.hangs() } else { button }.build(theme()),
            id,
            open,
            MeetingUiAction::OpenPrivacySettings(MeetingAudioSource::SystemAudio),
            frame,
            cx,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_silent_start_gets_time_and_missing_sound_does_not() {
        let mut session = SessionSnapshot {
            system_audio_activity: AudioSourceActivity::Quiet,
            elapsed_seconds: 6,
            ..Default::default()
        };
        assert_eq!(CallAudio::of(&session), None);
        session.elapsed_seconds = CallAudio::PATIENCE;
        assert_eq!(CallAudio::of(&session), Some(CallAudio::Silent));
        session.elapsed_seconds = 6;
        session.system_audio_activity = AudioSourceActivity::NoAudio;
        assert_eq!(CallAudio::of(&session), Some(CallAudio::Missing));
    }

    #[test]
    fn the_buttons_of_a_banner_stand_beside_each_other_where_they_fit() {
        for words in [
            [("Try again", true), ("Open System Settings", true)],
            [("Повторить", true), ("Открыть Системные настройки", true)],
        ] {
            assert!(stand_beside(720., 1., words));
            assert!(stand_beside(520., 1., words));
            assert!(!stand_beside(520., 2., words));
        }
    }

    #[test]
    fn only_a_failure_is_read_as_a_meeting_error() {
        let named = |tone| {
            let (target, name) = message_node(tone);
            (target, text(MeetingLanguage::Russian, name.0, name.1))
        };
        assert_eq!(
            named(Tone::Danger),
            (Target::MeetingError, "Ошибка встречи")
        );
        // Sleep and a request without enough conversation.
        for tone in [Tone::Warning, Tone::Accent] {
            assert_eq!(named(tone), (Target::MeetingMessage, "Сообщение о встрече"));
        }
    }

    #[test]
    fn a_question_goes_first_and_a_lasting_condition_is_not_counted() {
        let keys = |queue: &Queue| queue.told.iter().map(|(key, ..)| *key).collect::<Vec<_>>();
        let mut queue = Queue::default();
        // Privacy could not be turned on, and then somebody stops the audio.
        queue.tell("panel", NOTE, div());
        queue.ask("stop-cloud", NOTE, div());
        queue.remark("privacy", NOTE, div());
        assert_eq!(keys(&queue), ["stop-cloud", "panel"]);
        assert_eq!(turns(&keys(&queue), None).unwrap().0, 0);
        let mut queue = Queue::default();
        queue.remark("privacy", NOTE, div());
        assert_eq!(keys(&queue), ["privacy"]);
    }

    #[test]
    fn one_message_shows_and_the_count_leads_through_the_others() {
        assert_eq!(turns(&[], None), None);
        let keys = ["reply", "stopped", "diagnostics"];
        let (shown, next) = turns(&keys, None).unwrap();
        assert_eq!((shown, next.shown), (0, "stopped"));
        let (shown, next) = turns(&keys, Some(next)).unwrap();
        assert_eq!((shown, next.shown), (1, "diagnostics"));
        let (shown, next) = turns(&keys, Some(next)).unwrap();
        assert_eq!((shown, next.shown), (2, "reply"));
        // A message that is more serious takes the place at once, and so
        // does the first one when the other is gone.
        assert_eq!(
            turns(&["stop-cloud", "diagnostics"], Some(next)).unwrap().0,
            0
        );
        let gone = MessageTurn {
            first: "reply",
            shown: "stopped",
        };
        assert_eq!(turns(&["reply", "privacy"], Some(gone)).unwrap().0, 0);
    }
}
