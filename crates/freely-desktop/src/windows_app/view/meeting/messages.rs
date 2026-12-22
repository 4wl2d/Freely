//! Messages between the composer and the view row: confirmations, failures
//! and news. They take room from the page and never move the composer, and
//! one shows at a time, so the page always keeps its place.
use super::footer::END;
use super::notice::{after_breaking_off, notice, problem, BROKE_OFF};
use super::reading::failure_title;
use super::stopped::go_on_without;
use super::Page;
use crate::windows_app::accessibility::Target;
use crate::windows_app::meeting_layout::{
    notice_key, CallAudio, Fix, MessageTurn, SavedFile, Step, Tab, TranscriptMark,
};
use crate::windows_app::view::appearance::hint_issue_message;
use crate::windows_app::view::{display_privacy_notice, feedback};
use crate::windows_app::LiveMeeting;
use crate::windows_app::{diagnostics, presentation, screen_context, MeetingFile};
use freely_app::AnswerRetry;
use freely_core::{AnswerLifecycle, GenerationId, SessionPhase};
use freely_desktop::answer_actions::failure_text;
use freely_desktop::icons::{icon_sized, Icon};
use freely_desktop::kit::{self, Role, Size};
use freely_desktop::page::text_lines::cut;
use freely_desktop::page::{self, words_width, PANEL_INSET};
use freely_desktop::theme::{space, text, Tone};
use gpui::{
    div, prelude::*, px, rems, rgb, AnyElement, Div, FontWeight, HighlightStyle, SharedString,
    Stateful, StyledText, Window,
};

/// The height of a window that has no room for a banner and the page under
/// it, in points at 100% text size.
const LOW: f32 = 500.;
/// Below this height one line of a question fits over its buttons.
const ASKED: f32 = 170.;
/// Below this height, in the same points, the note about captures would take
/// the place of the words of the call. The shield in the header goes on saying
/// it, as in the strip.
const NOTE: f32 = 300.;
/// From this width a message has room for its buttons beside its words.
const ROOMY: f32 = 460.;

/// The key of the message about one side of the call that stopped.
const STOPPED: &str = "stopped";

const OPEN_SETTINGS: (&str, &str) = ("Open Windows settings", "Открыть Параметры Windows");

/// The messages behind the one on screen.
struct More {
    others: usize,
    next: MessageTurn,
}

/// The title of a message with its explanation, and where the title ends.
fn joined(title: &str, body: &str) -> (String, usize) {
    if title.is_empty() {
        return (body.to_owned(), 0);
    }
    if body.is_empty() {
        return (title.to_owned(), title.len());
    }
    let whole = page::joined(title, body);
    let end = whole.len() - body.len() - 1;
    (whole, end)
}

/// Where the sentences of a message end.
fn sentences(body: &str) -> Vec<usize> {
    let mut ends: Vec<usize> = body
        .match_indices(['.', '?', '!'])
        .map(|(at, mark)| at + mark.len())
        .filter(|end| body[*end..].chars().next().is_none_or(char::is_whitespace))
        .filter(|end| *end < body.len())
        .collect();
    ends.push(body.len());
    ends
}

/// As much of a message as `fits`: its whole sentences, or else the most of
/// the first one with an ellipsis. A few words of a sentence say nothing.
fn shortened(title: &str, body: &str, mut fits: impl FnMut(&str) -> bool) -> String {
    let count = |words: &str| words.split_whitespace().count();
    let first = count(&body[..sentences(body)[0]]);
    for end in sentences(body).into_iter().rev().filter(|end| *end > 0) {
        let (words, _) = joined(title, body[..end].trim_end());
        if fits(&words) {
            return words;
        }
    }
    for (at, _) in body.rmatch_indices(char::is_whitespace) {
        let start = body[..at].trim_end_matches(|letter: char| !letter.is_alphanumeric());
        if count(start) * 3 < first * 2 {
            break;
        }
        let (words, _) = joined(title, &format!("{start}…"));
        if fits(&words) {
            return words;
        }
    }
    let cut = |(at, _)| format!("{}…", title[..at].trim_end_matches(['.', ',', ' ']));
    let ends = title.rmatch_indices(char::is_whitespace).map(cut);
    std::iter::once(title.to_owned())
        .chain(ends)
        .find(|words| fits(words))
        .unwrap_or_else(|| title.to_owned())
}

/// How many lines some words take when the first `bold` bytes are a title.
pub(in crate::windows_app::view) fn rows(
    words: &str,
    bold: usize,
    width: f32,
    window: &mut Window,
) -> usize {
    let mut style = window.text_style();
    let plain = style.to_run(words.len().saturating_sub(bold));
    style.font_weight = FontWeight::SEMIBOLD;
    let title = style.to_run(bold.min(words.len()));
    let size = window.rem_size() * text::body().0;
    window
        .text_system()
        .shape_text(
            words.to_owned().into(),
            size,
            &[title, plain],
            Some(px(width.max(1.))),
            None,
        )
        .map_or(1, |lines| {
            lines
                .iter()
                .map(|line| line.wrap_boundaries().len() + 1)
                .sum()
        })
}

impl CallAudio {
    pub(in crate::windows_app::view) fn words(self) -> [(&'static str, &'static str); 2] {
        match self {
            Self::Missing => [
                ("No call audio yet", "Звука встречи пока нет"),
                (
                    "If you hear the call, check in Windows settings where it plays.",
                    "Если вы слышите встречу, проверьте в Параметрах Windows, где звучит её звук.",
                ),
            ],
            Self::Silent => [
                ("The call is silent so far", "Во встрече пока тишина"),
                (
                    "If you already hear someone, check where the call plays.",
                    "Если кого-то уже слышно, проверьте, где звучит встреча.",
                ),
            ],
            Self::Gone => [
                (
                    "Nothing from the call for a while",
                    "Звука встречи давно нет",
                ),
                (
                    "If the others are talking, check where the call plays.",
                    "Если собеседники говорят, проверьте, где звучит встреча.",
                ),
            ],
        }
    }
}

/// Everything there is to say, the most serious first: the reply to what was
/// just pressed, then what keeps the meeting from being heard, then news.
#[derive(Default)]
struct Queue {
    /// One of these shows, and a count leads to the others.
    told: Vec<(&'static str, Told)>,
    /// Lasting states with a switch of their own, such as automatic screen
    /// context. They never wait.
    states: Vec<AnyElement>,
}

impl Queue {
    fn tell(&mut self, key: &'static str, message: Option<impl Into<Told>>) {
        self.told
            .extend(message.map(|message| (key, message.into())));
    }

    /// The place of the message that shows, and the turn after it.
    fn turn(&self, asked: Option<MessageTurn>) -> Option<(usize, MessageTurn)> {
        let keys: Vec<&'static str> = self.told.iter().map(|(key, _)| *key).collect();
        MessageTurn::of(&keys, asked)
    }
}

/// Something in the queue. Only the one whose turn it is gets drawn.
enum Told {
    Message(Box<Message>),
    /// Another page draws it.
    Drawn(AnyElement),
}

impl From<Message> for Told {
    fn from(message: Message) -> Self {
        Self::Message(Box::new(message))
    }
}

impl From<Div> for Told {
    fn from(drawn: Div) -> Self {
        Self::Drawn(drawn.into_any_element())
    }
}

/// "2 more messages", as in setup.
fn waiting_words(count: usize, russian: bool) -> String {
    match (count, russian) {
        (_, true) => format!("Ещё сообщений: {count}"),
        (1, false) => "1 more message".to_owned(),
        (_, false) => format!("{count} more messages"),
    }
}

/// A button of a message, and the same as an icon for a row that has no room
/// for its words.
struct Action {
    words: &'static str,
    button: Stateful<Div>,
    icon: Option<Stateful<Div>>,
    /// The same for the place under the words, if only its own words show
    /// there. They start where the ones above do.
    hanging: Option<Stateful<Div>>,
}

impl Action {
    fn placed(self, under_words: bool) -> Stateful<Div> {
        self.hanging.filter(|_| under_words).unwrap_or(self.button)
    }
}

/// The parts of a message.
struct Message {
    tone: Tone,
    title: String,
    body: String,
    /// Buttons, the most useful one first.
    actions: Vec<Action>,
    dismiss: Option<Stateful<Div>>,
    /// What UI Automation announces it as.
    spoken: Target,
    /// It waits for an answer, so also the smallest window explains it.
    asks: bool,
}

impl Message {
    fn new(tone: Tone, title: impl Into<String>, body: impl Into<String>) -> Self {
        Self {
            tone,
            title: title.into(),
            body: body.into(),
            actions: Vec::new(),
            dismiss: None,
            spoken: Target::WindowFeedback,
            asks: false,
        }
    }

    /// A plain sentence without a title.
    fn fact(words: &'static str) -> Self {
        Self::new(Tone::Neutral, "", words)
    }

    fn action(mut self, action: Option<Action>) -> Self {
        self.actions.extend(action);
        self
    }

    fn dismiss(mut self, button: Stateful<Div>) -> Self {
        self.dismiss = Some(button);
        self
    }

    fn spoken(self, spoken: Target) -> Self {
        Self { spoken, ..self }
    }

    fn asks(self) -> Self {
        Self { asks: true, ..self }
    }
}

/// An answer that did not arrive, or not all of it.
pub(super) struct FailedAnswer {
    pub(super) id: GenerationId,
    pub(super) title: &'static str,
    /// Why, as the service or the meeting explains it.
    pub(super) words: String,
    pub(super) retry: Option<AnswerRetry>,
}

impl Page<'_> {
    /// A low window keeps its last lines for the words of the call.
    fn low(self) -> bool {
        self.room.height < LOW
    }

    /// Messages under the composer, the one whose turn it is first.
    pub(super) fn messages(self, window: &mut Window) -> Vec<AnyElement> {
        let queue = self.queue(window);
        self.one_message(queue, window)
    }

    /// Whether the message on screen names the side of the call that stopped.
    pub(super) fn tells_of_a_stopped_side(self, window: &mut Window) -> bool {
        let queue = self.queue(window);
        queue
            .turn(self.live.view.message)
            .is_some_and(|(shown, _)| queue.told[shown].0 == STOPPED)
    }

    fn queue(self, window: &mut Window) -> Queue {
        let live = self.live;
        let mut queue = Queue::default();
        self.panel_messages(&mut queue, window);
        if live.broke_off() {
            let [title, words] = [BROKE_OFF, after_breaking_off(!live.nothing_heard())]
                .map(|(en, ru)| self.style.t(en, ru));
            let message = Message::new(Tone::Danger, title, words).action(self.end_action());
            queue.tell("broke-off", Some(message));
        }
        self.reply_messages(&mut queue);
        self.audio_messages(&mut queue);
        // A page over the meeting keeps its room for its own question. The
        // news waits until the meeting is back.
        if live.setup_sheet_open() {
            return queue;
        }
        self.news(&mut queue);
        if queue.told.is_empty() {
            queue.tell("privacy", self.capture_limit(window));
        }

        let style = self.style;
        if screen_context::active(live.status.phase) && live.screen_control.speaks() {
            queue
                .states
                .push(self.state(screen_context::render(live, style, self.frame, self.cx)));
        }
        // Under an answer the same line stands beneath the words.
        if live.tab() == Tab::Transcript {
            queue
                .states
                .extend(self.shared().map(|shared| self.state(shared)));
        }
        queue
    }

    /// A lasting state starts where the messages over it do.
    fn state(self, line: Div) -> AnyElement {
        div().px(px(space::XS)).child(line).into_any_element()
    }

    /// What others see in Freely Presentation, and the way to add the answer.
    pub(in crate::windows_app::view) fn shared(self) -> Option<Div> {
        let live = self.live;
        let shown = presentation::can_present(&live.status)
            && live.presentation.picker.is_none()
            && (live.presentation.error.is_some() || live.presentation.status(self.cx).is_some());
        shown.then(|| presentation::render_controls(live, self.style, self.frame, self.cx))
    }

    /// The message whose turn it is, a count of the others, and the states.
    fn one_message(self, queue: Queue, window: &mut Window) -> Vec<AnyElement> {
        let mut items = Vec::new();
        if let Some((shown, next)) = queue.turn(self.live.view.message) {
            let others = queue.told.len() - 1;
            let mut more = (others > 0).then_some(More { others, next });
            let told = queue.told.into_iter().nth(shown);
            items.extend(told.map(|(_, told)| {
                match told {
                    Told::Message(message) => {
                        self.told(*message, &mut more, window).into_any_element()
                    }
                    Told::Drawn(drawn) if self.room.low() => div()
                        .flex()
                        .items_center()
                        .gap(px(space::M))
                        .child(div().flex_1().min_w_0().child(drawn))
                        .children(more.take().map(|more| self.more(more, false)))
                        .into_any_element(),
                    Told::Drawn(drawn) => drawn,
                }
            }));
            items.extend(more.map(|more| {
                div()
                    .flex()
                    .justify_end()
                    .child(self.more(more, true))
                    .into_any_element()
            }));
        }
        items.extend(queue.states);
        items
    }

    /// Turns to the next message. Without room for words it is an arrow.
    fn more(self, more: More, words: bool) -> Stateful<Div> {
        let theme = self.style.theme;
        let count = waiting_words(more.others, self.style.russian());
        let button = if words {
            kit::button("next-message", count.clone())
                .role(Role::Quiet)
                .size(Size::Small)
                .trailing(Icon::ChevronRight)
                .build(theme)
        } else {
            kit::icon_button("next-message", Icon::ChevronRight)
                .size(Size::Small)
                .build(theme)
                .tooltip(kit::tooltip(theme, count.clone()))
        };
        self.step(button, &count, Step::ShowMessage(more.next))
            .flex_none()
    }

    /// A message in the form the window has room for: a banner, or one or two
    /// lines on the open sky, which take the way to `more` messages along.
    fn told(self, message: Message, more: &mut Option<More>, window: &mut Window) -> Div {
        let label = joined(&message.title, &message.body).0;
        let spoken = message.spoken;
        let line =
            self.low() || matches!(message.tone, Tone::Neutral | Tone::Accent | Tone::Success);
        let drawn = if line {
            self.line(message, more.take(), window)
        } else {
            self.banner(message, window)
        };
        // UI Automation follows the order of painting: what the message says
        // comes before its buttons.
        div()
            .relative()
            .children(self.frame.map(|frame| frame.marker(spoken, label, None)))
            .child(drawn)
    }

    /// What a banner leaves for words and buttons, without the panel's inset,
    /// its own padding and edge, its disc and the gap after it.
    fn banner_room(self, window: &Window) -> f32 {
        f32::from(window.viewport_size().width)
            - 2. * (PANEL_INSET + space::L + 1.)
            - 1.5 * 16. * self.room.scale
            - (space::M + 2.)
    }

    /// The same for a message on the open sky, without its icon.
    fn line_room(self, window: &Window) -> f32 {
        f32::from(window.viewport_size().width)
            - 2. * PANEL_INSET
            - space::XS
            - (16. * self.room.scale + space::M)
    }

    /// Small buttons that only have words, beside each other.
    fn small_buttons(self, words: &[&'static str], window: &mut Window) -> f32 {
        let padding = 1.25 * 16. * self.room.scale;
        let mut width = |words: &&'static str| {
            words_width((*words).into(), text::body(), window) + padding + space::XS
        };
        words.iter().map(&mut width).sum()
    }

    fn banner(self, message: Message, window: &mut Window) -> Div {
        let room = self.banner_room(window);
        let needed = self.actions_width(&message, window);
        let body = (!message.body.is_empty()).then(|| message.body.clone());
        let mut banner = kit::banner(message.tone, message.title.clone()).body_when(body);
        let actions = message.actions.into_iter();
        if actions.len() > 0 {
            // The banner would wrap them, and then stand as tall as if they
            // always did.
            banner = banner.action(
                div()
                    .flex()
                    .items_start()
                    .gap(px(space::M))
                    .when(needed > room, |buttons| buttons.flex_col())
                    .children(
                        actions
                            .enumerate()
                            .map(|(at, action)| action.placed(at == 0)),
                    ),
            );
        }
        if let Some(dismiss) = message.dismiss {
            banner = banner.dismiss(dismiss);
        }
        banner.build(self.style.theme)
    }

    /// A small button with an icon and these words, with the gap after it.
    fn button_width(self, words: SharedString, window: &mut Window) -> f32 {
        // Padding, an icon with its gap and the border.
        words_width(words, text::body(), window)
            + 2.25 * 16. * self.room.scale
            + space::S
            + 2.
            + space::M
    }

    /// The buttons of a message beside each other, with the gap after each.
    fn actions_width(self, message: &Message, window: &mut Window) -> f32 {
        let words = message.actions.iter().map(|action| action.words);
        words
            .map(|words| self.button_width(words.into(), window))
            .sum()
    }

    fn line(self, message: Message, more: Option<More>, window: &mut Window) -> Div {
        let theme = self.style.theme;
        let p = theme.palette;
        let glyph = match message.tone {
            Tone::Danger => Icon::Error,
            Tone::Warning => Icon::Warning,
            Tone::Success => Icon::Success,
            _ => Icon::Info,
        };
        let rem = 16. * self.room.scale;
        let square = Size::Small.height().0 * rem + space::M;
        let taken = |part: bool| if part { square } else { 0. };
        let room = self.line_room(window);
        let close = taken(message.dismiss.is_some());
        let buttons = self.actions_width(&message, window);
        let count = more.as_ref().map_or(0., |more| {
            let words = waiting_words(more.others, self.style.russian());
            self.button_width(words.into(), window)
        });
        // The question stands close to its buttons where it is alone.
        let close_up = message.asks && self.asks_in_small();
        // The smallest window keeps one row for a message, and the rest for
        // the words of the call. There a button without room is an icon.
        let one = self.room.low() && !message.asks;
        let title = words_width(message.title.clone().into(), text::body(), window);
        let rest = close + taken(more.is_some());
        let icons = one && title + buttons + rest > room;
        // What stands at the right: the buttons over the count, or both in a
        // row where there is only one of them.
        let right = if icons {
            message.actions.len() as f32 * square + rest
        } else if one {
            buttons + rest
        } else if message.actions.is_empty() {
            count + close
        } else {
            (buttons + close).max(count)
        };
        // The buttons of a question matter more than its second line. The
        // tooltip and the accessibility name have all of it.
        let alone = close_up && self.room.height < ASKED;
        // Half a title could say the opposite, so it goes on under itself.
        let wraps = one && title > room - right;
        let most = if (one && !wraps) || alone { 1 } else { 2 };
        let (whole, bold) = joined(&message.title, &message.body);
        // A question is asked together with what the answer does.
        let explains = |width: f32, window: &mut Window| {
            let first = sentences(&message.body)[0];
            let (words, bold) = joined(&message.title, &message.body[..first]);
            !message.asks || !self.low() || rows(&words, bold, width, window) <= most
        };
        let beside = one || (self.room.width >= ROOMY && explains(room - right, window));
        let width = room - if beside { right } else { close };
        let said = if self.low() {
            shortened(&message.title, &message.body, |words| {
                rows(words, bold, width, window) <= most
            })
        } else {
            whole.clone()
        };
        let bold = bold.min(said.len());
        let title = HighlightStyle {
            color: Some(rgb(p.ink).into()),
            font_weight: Some(FontWeight::SEMIBOLD),
            ..Default::default()
        };
        // A plain fact has no title.
        let title = (bold > 0).then_some((0..bold, title));
        let words = move || StyledText::new(said.clone()).with_highlights(title.clone());
        // Both answers to a question stay in sight, so they share its row.
        let labels: Vec<_> = message.actions.iter().map(|action| action.words).collect();
        let snug = message.asks && self.small_buttons(&labels, window) > width;
        let actions = message.actions.into_iter().enumerate();
        let actions = actions.map(|(at, mut action)| {
            let icon = action.icon.take().filter(|_| icons);
            icon.unwrap_or_else(|| action.placed(at == 0 && !beside))
                .flex_none()
                .when(snug, |button| {
                    button.text_size(text::caption()).px(px(space::S))
                })
        });
        // The count says itself in words where they fit.
        let counted = !one && (beside || buttons + count <= room);
        let more = more.map(|more| self.more(more, counted));
        let dismiss = message.dismiss.map(|dismiss| dismiss.flex_none());
        let row = || div().flex().flex_none().items_center().gap(px(space::M));
        let stands = beside && right > 0. || dismiss.is_some();
        let (right, below) = if !beside {
            let below = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(space::XS))
                .children(actions)
                .children(more.map(|more| more.ml_auto()));
            (row().children(dismiss), Some(below))
        } else if one || count == 0. || actions.len() == 0 {
            (
                row().children(actions).children(more).children(dismiss),
                None,
            )
        } else {
            let column = div()
                .flex()
                .flex_col()
                .flex_none()
                .items_end()
                .gap(px(space::XXS))
                .child(row().children(actions).children(dismiss))
                .children(more);
            (column, None)
        };
        div()
            .flex()
            .flex_none()
            .items_start()
            .gap(px(space::M))
            .pl(px(space::XS))
            .text_size(text::body())
            .line_height(rems(1.25))
            .text_color(rgb(p.muted))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .h(if close_up {
                        rems(1.25)
                    } else {
                        Size::Small.height()
                    })
                    .child(icon_sized(glyph, rems(1.)).text_color(rgb(p.tone(message.tone)))),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(space::XS))
                    .child(
                        div()
                            .id("message-words")
                            .when(!close_up, |words| words.py(rems(0.1875)))
                            .when(self.low(), |line| line.tooltip(kit::tooltip(theme, whole)))
                            .child(if one {
                                cut(most, words)
                            } else {
                                div().child(words())
                            }),
                    )
                    .children(below),
            )
            .children(stands.then_some(right))
    }

    fn close(self, id: &'static str, target: Target, name: &'static str) -> Stateful<Div> {
        self.tool(
            kit::icon_button(id, Icon::Close).size(Size::Small),
            target,
            name,
        )
    }

    /// A button of a message with an icon that can stand for its words.
    /// `bind` gives either form its action and its name.
    fn action(
        self,
        id: &'static str,
        words: &'static str,
        icon: Icon,
        role: Role,
        bind: impl Fn(kit::Button) -> Stateful<Div>,
    ) -> Action {
        let button = || {
            kit::button(id, words)
                .role(role)
                .size(Size::Small)
                .icon(icon)
        };
        Action {
            words,
            button: bind(match role {
                Role::Secondary => button().raised(),
                _ => button(),
            }),
            hanging: (role == Role::Quiet).then(|| bind(button().hangs())),
            icon: Some(
                bind(kit::icon_button(id, icon).size(Size::Small))
                    .tooltip(kit::tooltip(self.style.theme, words)),
            ),
        }
    }

    /// One that runs a step of the page.
    fn fix(self, id: &'static str, words: &'static str, icon: Icon, step: Step) -> Action {
        self.action(id, words, icon, Role::Secondary, |button| {
            self.step(button.build(self.style.theme), words, step.clone())
        })
    }

    /// The way to Windows settings under a message.
    fn windows_settings(self, fix: Fix) -> Action {
        let words = self.style.t(OPEN_SETTINGS.0, OPEN_SETTINGS.1);
        let button = || self.windows_button().role(Role::Quiet).size(Size::Small);
        let icon = kit::icon_button("open-windows-settings", Icon::External).size(Size::Small);
        Action {
            words,
            button: self.open_windows(fix, button()),
            icon: Some(
                self.open_windows(fix, icon)
                    .tooltip(kit::tooltip(self.style.theme, words)),
            ),
            hanging: Some(self.open_windows(fix, button().hangs())),
        }
    }

    pub(in crate::windows_app::view) fn windows_button(self) -> kit::Button {
        let words = self.style.t(OPEN_SETTINGS.0, OPEN_SETTINGS.1);
        kit::button("open-windows-settings", words).trailing(Icon::External)
    }

    /// Opens a page of Windows settings.
    pub(in crate::windows_app::view) fn open_windows(
        self,
        fix: Fix,
        button: kit::Button,
    ) -> Stateful<Div> {
        let open = self.style.t(OPEN_SETTINGS.0, OPEN_SETTINGS.1);
        self.step(button.build(self.style.theme), open, Step::OpenFix(fix))
    }

    /// Notices of the panel itself, and the question before cloud audio stops
    /// for good.
    fn panel_messages(self, queue: &mut Queue, window: &mut Window) {
        let style = self.style;
        // It was asked for just now, so nothing stands before it.
        if self.live.can_revoke_cloud_speech() && self.live.view.confirm_stop_cloud {
            queue.tell("stop-cloud", Some(self.stop_cloud_question(window)));
        }
        let status = self.view.privacy_status();
        queue.tell("panel", style.privacy_failure(status, self.frame, self.cx));
        let hiding = self
            .view
            .display_share
            .as_ref()
            .and_then(|owner| owner.notice);
        if let Some(notice) = hiding {
            let words = display_privacy_notice(style, notice);
            queue.tell(
                "display",
                Some(kit::status_line(style.theme, Tone::Accent, words).pl(px(space::XS))),
            );
        }
    }

    /// Stop sending audio cannot be undone for this meeting, so it asks first.
    /// UI Automation announces the question as the cloud audio status and
    /// reads it before Stop and Cancel.
    fn stop_cloud_question(self, window: &mut Window) -> Message {
        let style = self.style;
        let stop = style.t("Stop sending audio", "Остановить отправку звука");
        let cancel = style.t("Cancel", "Отмена");
        let small = self.asks_in_small();
        let question = match (self.cloud_provider(), style.russian()) {
            (_, false) if small => "Stop sending audio?".to_owned(),
            (_, true) if small => "Остановить отправку?".to_owned(),
            (Some(provider), false) => format!("Stop sending audio to {provider}?"),
            (Some(provider), true) => format!("Остановить отправку звука в {provider}?"),
            (None, false) => "Stop sending audio for cloud transcription?".to_owned(),
            (None, true) => "Остановить отправку звука для облачной расшифровки?".to_owned(),
        };
        let consequence = if small {
            style.t(
                "Transcription stops. You can still ask about what was said. To transcribe again, start a new meeting.",
                "Расшифровка остановится. Спрашивать о сказанном можно и дальше. Чтобы снова расшифровывать, начните новую встречу.",
            )
        } else {
            style.t(
                "Transcription stops for this meeting. You can still ask about what was said. To transcribe again, start a new meeting.",
                "Расшифровка этой встречи остановится. Спрашивать о сказанном можно и дальше. Чтобы снова расшифровывать, начните новую встречу.",
            )
        };
        let button = |id, words, name, role, target| {
            let button = kit::button(id, words).role(role).size(Size::Small);
            Some(Action {
                words,
                button: self.command(button, target, name, None),
                icon: None,
                hanging: None,
            })
        };
        // The question over it says of what. The button's name says it too.
        let room = if self.low() {
            self.line_room(window)
        } else {
            self.banner_room(window)
        };
        let word = if small || self.small_buttons(&[stop, cancel], window) > room {
            style.t("Stop", "Остановить")
        } else {
            stop
        };
        Message::new(Tone::Warning, question, consequence)
            .action(button(
                "confirm-stop-cloud-audio",
                word,
                stop,
                Role::Destructive,
                Target::ConfirmStopCloudAudio,
            ))
            .action(button(
                "cancel-stop-cloud-audio",
                cancel,
                cancel,
                Role::Quiet,
                Target::CancelStopCloudAudio,
            ))
            .spoken(Target::CloudSpeechStatus)
            .asks()
    }

    /// Why what was just asked for got no answer, or no file.
    fn reply_messages(self, queue: &mut Queue) {
        let live = self.live;
        let style = self.style;
        let close = style.t("Dismiss", "Закрыть");
        let status = &live.status;
        let reply = problem(status)
            .and_then(|problem| notice(&problem, style))
            .filter(|_| {
                !live
                    .view
                    .notice_dismissed(status.error.as_deref(), status.refusal_revision)
            });
        if let Some(notice) = reply {
            let drawn = notice_key(status);
            let dismiss = kit::icon_button("dismiss-meeting-notice", Icon::Close)
                .size(Size::Small)
                .build(style.theme)
                .tooltip(kit::tooltip(style.theme, close));
            let dismiss = self.act(dismiss, move |view, _, cx| {
                if let Some(drawn) = &drawn {
                    view.dismiss_meeting_notice(drawn, cx);
                }
            });
            let body = notice.body.unwrap_or_default();
            let message = Message::new(notice.tone, notice.title, body).dismiss(self.named(
                dismiss,
                Target::DismissMeetingNotice,
                close,
            ));
            queue.tell("reply", Some(message));
        }

        // The page of the answer says itself why there is none.
        let failed = self
            .failed_answer()
            .filter(|_| live.answers() && live.tab() != Tab::Answer);
        if let Some(failed) = failed {
            let again = style.t("Try again", "Повторить");
            let retry = failed.retry.map(|retry| {
                let id = "message-retry-answer";
                self.action(id, again, Icon::Retry, Role::Secondary, |button| {
                    self.retry(button, retry, again)
                })
            });
            let dismiss = kit::icon_button("dismiss-answer-failure", Icon::Close)
                .size(Size::Small)
                .build(style.theme)
                .tooltip(kit::tooltip(style.theme, close));
            let message = Message::new(Tone::Danger, failed.title, failed.words)
                .action(retry)
                .dismiss(self.step(dismiss, close, Step::PutFailureAway(failed.id)));
            queue.tell("answer", Some(message));
        }

        if let Some(error) = live.view.save_error.as_deref() {
            let failure = feedback::describe(error, style.russian());
            let body = failure.detail.clone().unwrap_or_default();
            let again = style.t("Save again…", "Сохранить ещё раз…");
            let message = Message::new(Tone::Danger, failure.title, body)
                .action(Some(self.fix(
                    "save-again",
                    again,
                    Icon::Export,
                    Step::SaveAgain,
                )))
                .dismiss(self.close("dismiss-save-failure", Target::DismissSavedFile, close));
            queue.tell("save-failed", Some(message));
        }
    }

    /// The answer that failed, until its message is put away.
    pub(super) fn failed_answer(self) -> Option<FailedAnswer> {
        let live = self.live;
        let russian = self.style.russian();
        let answer = live
            .answer
            .presentation
            .displayed()
            .filter(|answer| answer.lifecycle == AnswerLifecycle::Failed)
            .filter(|answer| live.view.failure_put_away != Some(answer.id()))?;
        let raw = answer
            .error
            .as_ref()
            .map_or(live.answer.diagnostics.status.as_str(), |error| {
                error.user_action.as_str()
            });
        Some(FailedAnswer {
            id: answer.id(),
            title: failure_title(!answer.text.trim().is_empty(), russian),
            words: failure_text(raw, russian),
            retry: live.answer_controls().retry,
        })
    }

    /// Asks the same again after an answer failed.
    pub(in crate::windows_app::view) fn retry(
        self,
        button: kit::Button,
        retry: AnswerRetry,
        name: &str,
    ) -> Stateful<Div> {
        let button = self.act_once(button.build(self.style.theme), move |view, window, cx| {
            view.repeat_answer(retry, window, cx);
        });
        self.named(button, Target::RetryAnswer, name)
    }

    /// Where ending is the only way forward, the banner offers it. In a low
    /// window End stands in the water of the same small page.
    fn end_action(self) -> Option<Action> {
        let end = self.style.t(END[0].0, END[0].1);
        (!self.low()).then(|| {
            let button = kit::button("banner-end-meeting", end)
                .role(Role::Secondary)
                .raised()
                .size(Size::Small)
                .build(self.style.theme);
            Action {
                words: end,
                button: self.step(button, end, Step::End),
                icon: None,
                hanging: None,
            }
        })
    }

    /// What keeps the meeting from being heard.
    fn audio_messages(self, queue: &mut Queue) {
        let live = self.live;
        let style = self.style;
        let status = &live.status;
        // One message says that everything stopped.
        if live.broke_off() {
            return;
        }
        if live.cloud_revoked() {
            // The same words as the header.
            let (en, ru) = after_the_cloud(live);
            let message = Message::new(
                Tone::Warning,
                style.t("Cloud audio stopped", "Отправка звука остановлена"),
                style.t(en, ru),
            )
            .action(self.end_action());
            queue.tell("revoked", Some(message.spoken(Target::CloudSpeechStatus)));
        }

        if status.system_paused && status.phase == SessionPhase::Paused {
            // Resume is the filled button in the water.
            let message = Message::new(
                Tone::Warning,
                style.t(
                    "Paused for sleep or screen lock",
                    "Пауза из-за сна или блокировки экрана",
                ),
                style.t(
                    "Nothing was captured while paused. Resume when you are ready.",
                    "Во время паузы звук не записывался. Продолжите, когда будете готовы.",
                ),
            );
            queue.tell("paused", Some(message));
        }

        if let Some(stopped) = live.stopped(style).filter(|_| !live.cloud_revoked()) {
            let failed = live.failed_sources();
            let again = style.t("Try again", "Повторить");
            let (en, ru) = go_on_without(&failed);
            let aside = style.t(en, ru);
            // A second side that stops is news, also to someone who had
            // turned to another message.
            let key = if failed.len() > 1 {
                "stopped-both"
            } else {
                STOPPED
            };
            let retry = failed
                .iter()
                .all(|source| live.source_action(*source).is_some())
                .then(|| {
                    self.fix(
                        "retry-stopped-audio",
                        again,
                        Icon::Retry,
                        Step::RetryAudio(failed.clone(), status.interruption_revision),
                    )
                });
            let settings = stopped.fix.map(|fix| self.windows_settings(fix));
            // The water keeps the mark of the side and its way back.
            let dismiss = kit::icon_button("dismiss-stopped-audio", Icon::Close)
                .size(Size::Small)
                .build(style.theme)
                .tooltip(kit::tooltip(style.theme, aside));
            let message = Message::new(Tone::Warning, stopped.title, stopped.line)
                .action(retry)
                .action(settings)
                .dismiss(self.step(dismiss, aside, Step::GoOnWithout(failed.clone())));
            queue.tell(key, Some(message));
        }

        // An empty page says this itself, in the middle and with its fix.
        if let Some(sound) = live.call_audio().filter(|_| !live.page_is_quiet()) {
            let [title, body] = sound.words().map(|(en, ru)| style.t(en, ru));
            let (key, tone) = match sound {
                CallAudio::Missing => ("no-call-audio", Tone::Warning),
                CallAudio::Silent => ("silent-call", Tone::Accent),
                CallAudio::Gone => ("call-went-silent", Tone::Accent),
            };
            let message =
                Message::new(tone, title, body).action(Some(self.windows_settings(Fix::Sound)));
            queue.tell(key, Some(message));
        }
    }

    /// What can wait until everything else was said.
    fn news(self, queue: &mut Queue) {
        let live = self.live;
        let style = self.style;
        let trouble = live
            .hotkey_issue
            .filter(|issue| live.answers() && live.view.shortcut_put_away != Some(*issue));
        if let Some(issue) = trouble {
            let change = style.t("Change shortcut", "Изменить сочетание");
            let close = style.t("Dismiss", "Закрыть");
            let button = (!live.screen_blocks()).then(|| {
                let id = "fix-hint-shortcut";
                self.action(id, change, Icon::Keyboard, Role::Secondary, |button| {
                    self.command(button, Target::OpenShortcuts, change, None)
                })
            });
            let title = style.t(
                "The Hint shortcut does not work",
                "Сочетание для подсказки не работает",
            );
            let dismiss = kit::icon_button("dismiss-shortcut", Icon::Close)
                .size(Size::Small)
                .build(style.theme)
                .tooltip(kit::tooltip(style.theme, close));
            let message = Message::new(Tone::Warning, title, hint_issue_message(issue, style))
                .action(button)
                .dismiss(self.step(dismiss, close, Step::PutShortcutAway(issue)));
            queue.tell("shortcut", Some(message));
        }
        if matches!(self.view.diagnostic_export, diagnostics::Export::Failed(_)) {
            queue.tell(
                "diagnostics",
                Some(diagnostics::render(self.view, None, style, self.cx)),
            );
        }
        if let Some(saved) = &live.view.saved {
            queue.tell("saved", Some(self.receipt(saved)));
        }
    }

    /// What a working privacy cannot promise. That is a condition and not
    /// news, so it stands only where nothing else is said, is not counted
    /// with the messages and goes away for the rest of the meeting. The
    /// shield keeps it in its tooltip.
    fn capture_limit(self, window: &mut Window) -> Option<Message> {
        let style = self.style;
        let low = self.room.low();
        let limit = style
            .privacy_limit(self.view.privacy_status(), low)
            .filter(|_| !self.live.view.capture_note_read && self.room.height >= NOTE)?;
        // The row of a low window has it whole or not at all: its icon with
        // a gap at the left, and the button to put it away at the right.
        let taken = (1. + Size::Small.height().0) * 16. * self.room.scale + 2. * space::M;
        let room = f32::from(window.viewport_size().width) - 2. * PANEL_INSET - space::XS - taken;
        if low && words_width(limit.into(), text::body(), window) > room {
            return None;
        }
        let close = style.t("Dismiss", "Закрыть");
        let dismiss = kit::icon_button("dismiss-capture-note", Icon::Close)
            .size(Size::Small)
            .build(style.theme)
            .tooltip(kit::tooltip(style.theme, close));
        Some(
            Message::fact(limit)
                .spoken(Target::PrivacyStatus)
                .dismiss(self.step(dismiss, close, Step::PutCaptureNoteAway)),
        )
    }

    /// The file this meeting saved last. It says so when more was said since.
    fn receipt(self, saved: &SavedFile) -> Message {
        let style = self.style;
        let title = match saved.kind {
            MeetingFile::Transcript => style.t("Transcript saved", "Транскрипт сохранён"),
            MeetingFile::TranscriptAndSummary => style.t(
                "Transcript and summary saved",
                "Транскрипт и итоги сохранены",
            ),
            MeetingFile::Summary => style.t("Summary saved", "Итоги сохранены"),
        };
        let reveal = style.t("Show in folder", "Показать в папке");
        let name = saved.path.file_name().map_or_else(
            || saved.path.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        );
        let grown = saved.kind == MeetingFile::Transcript
            && TranscriptMark::of(&self.live.transcript) != saved.contents;
        let body = if grown {
            let at = super::reading::clock(saved.at);
            match style.russian() {
                false => format!("{name} has the words up to {at}."),
                true => format!("В файле {name} реплики до {at}."),
            }
        } else {
            name
        };
        let id = "reveal-saved-file";
        let show = self.action(id, reveal, Icon::Folder, Role::Quiet, |button| {
            self.command(button, Target::RevealSavedFile, reveal, None)
        });
        Message::new(Tone::Success, title, body)
            .action(Some(show))
            .dismiss(self.close(
                "dismiss-saved-file",
                Target::DismissSavedFile,
                style.t("Dismiss", "Закрыть"),
            ))
    }
}

/// What is left of a meeting whose audio is no longer sent. One in which
/// nobody spoke has no words to ask about and no transcript.
fn after_the_cloud(live: &LiveMeeting) -> (&'static str, &'static str) {
    if live.nothing_heard() {
        (
            "Freely no longer hears this meeting. Start a new meeting to listen again.",
            "Freely больше не слышит эту встречу. Чтобы снова слушать, начните новую встречу.",
        )
    } else if live.answers() {
        (
            "Freely no longer hears this meeting. You can still ask about what was said. Start a new meeting to listen again.",
            "Freely больше не слышит эту встречу. О том, что уже сказано, можно спрашивать. Чтобы снова слушать, начните новую встречу.",
        )
    } else {
        (
            "Freely no longer hears this meeting. Its transcript is kept. Start a new meeting to listen again.",
            "Freely больше не слышит эту встречу. Транскрипт сохранён. Чтобы снова слушать, начните новую встречу.",
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_meeting_without_words_promises_no_transcript() {
        let mut live = crate::windows_app::surface_fixture::meeting_state(true);
        assert!(after_the_cloud(&live).0.contains("ask about what was said"));
        live.transcription_only = true;
        assert!(after_the_cloud(&live).0.contains("transcript is kept"));
        live.transcript.segments = Default::default();
        let (english, russian) = after_the_cloud(&live);
        assert!(!english.contains("transcript") && !english.contains("said"));
        assert!(!russian.contains("Транскрипт") && !russian.contains("сказано"));
    }

    #[test]
    fn a_question_keeps_its_own_mark() {
        assert_eq!(joined("Saved", "a.md").0, "Saved. a.md");
        assert_eq!(joined("Stop?", "It ends.").0, "Stop? It ends.");
        assert_eq!(joined("Stop?", ""), ("Stop?".to_owned(), 5));
        assert_eq!(joined("", "A fact."), ("A fact.".to_owned(), 0));
    }

    #[test]
    fn a_low_window_gets_whole_sentences_or_an_ellipsis() {
        let (title, body) = ("Stopped", "It is gone. Connect it, then try again.");
        let within = |letters: usize| move |words: &str| words.chars().count() <= letters;
        assert_eq!(
            shortened(title, body, within(99)),
            "Stopped. It is gone. Connect it, then try again."
        );
        assert_eq!(shortened(title, body, within(30)), "Stopped. It is gone.");
        assert_eq!(shortened(title, body, within(16)), "Stopped. It is…");
        assert_eq!(shortened(title, body, within(3)), "Stopped");
        // Part of a sentence shows only when it says most of it.
        let hear = "If you hear the call, check where it plays.";
        assert_eq!(
            shortened("No audio", hear, within(46)),
            "No audio. If you hear the call, check where…"
        );
        assert_eq!(shortened("No audio", hear, within(37)), "No audio");
        // A title that is too long itself ends with an ellipsis as well.
        let long = "Пауза из-за сна или блокировки экрана";
        assert_eq!(
            shortened(long, "", within(32)),
            "Пауза из-за сна или блокировки…"
        );
        assert_eq!(
            shortened(long, "Звука нет.", within(20)),
            "Пауза из-за сна или…"
        );
        let path = "C:\\Users\\Alex\\Freely transcript.md";
        assert_eq!(
            shortened("Saved", path, within(99)),
            "Saved. C:\\Users\\Alex\\Freely transcript.md"
        );
        assert_eq!(
            shortened("Встреча", "Звука нет уже минуту", within(24)),
            "Встреча. Звука нет уже…"
        );
    }

    #[test]
    fn the_first_sentence_of_a_message_is_whole() {
        let body = "Freely 1.2 stops here. Start again!";
        let ends = sentences(body);
        assert_eq!(&body[..ends[0]], "Freely 1.2 stops here.");
        assert_eq!(ends, [22, body.len()]);
        assert_eq!(sentences("C:\\notes.md"), [11]);
        assert_eq!(sentences(""), [0]);
    }

    #[test]
    fn a_count_leads_to_the_messages_that_wait_and_back() {
        let keys = ["stopped", "shortcut", "saved"];
        let (shown, next) = MessageTurn::of(&keys, None).unwrap();
        assert_eq!((shown, next.shown), (0, "shortcut"));
        let (shown, next) = MessageTurn::of(&keys, Some(next)).unwrap();
        assert_eq!((shown, next.shown), (1, "saved"));
        // Something more serious shows at once.
        let worse = ["stopped-both", "shortcut", "saved"];
        assert_eq!(MessageTurn::of(&worse, Some(next)).unwrap().0, 0);
        // One that was fixed meanwhile gives way to the first.
        let left = ["stopped", "saved"];
        let turn = MessageTurn {
            first: "stopped",
            shown: "shortcut",
        };
        assert_eq!(MessageTurn::of(&left, Some(turn)).unwrap().0, 0);
        assert_eq!(MessageTurn::of(&[], None), None);
    }
}
