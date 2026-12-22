//! The compact meeting strip: a small instrument for the length of a call.
//! One row of controls that keep their places, and under it one line that
//! says what matters most right now: a problem with its fix, an answer, or
//! the newest words. The voices run along the waterline underneath, so
//! nothing here reaches below [`horizon::clearance`].
use super::audio::{
    meeting_timer, source_activity, source_help, source_side, sources_summary, SourceSide,
};
use super::components::{small_button_width, PrivacyWords};
use super::header::{clock, heading_width, state_words, MeetingState, MARK};
use super::meeting::messages::CallAudio;
use super::meeting::{keycap_width, text_width};
use super::reading::{newest_state, AnswerState};
use super::session::{
    error_key, reply_problem, session_problem, MeetingUiAction, SessionProblem, StripLineOwner,
};
use super::{panel_surface, Copied, PanelView};
use crate::appearance::{theme, NARROW_WIDTH, PANEL_INSET};
use crate::native::meeting_accessibility::{
    AnswerControl, Frame as AccessibilityFrame, MeetingPanelControl, Target,
};
use crate::native::COMPACT_DRAG_HEIGHT;
use crate::view::text;
use freely_desktop::answer_actions::AnswerAction;
use freely_desktop::answer_text::first_sentence;
use freely_desktop::audio_actions::SourceAction;
use freely_desktop::horizon;
use freely_desktop::icons::{icon_sized, Icon};
use freely_desktop::kit::{self, Role, Size};
use freely_desktop::quick_actions;
use freely_desktop::theme::{space, text as type_scale, Tone};
use freely_mac_host::protocol::{
    AnswerGenerationId, AudioSourceActivity, MeetingAudioAction, MeetingAudioSource,
    MeetingLanguage, PresentationPhase, Route, SessionStatus, TranscriptDetail,
};
use gpui::{div, prelude::*, px, rems, rgb, Context, Div, FontWeight, Pixels, Stateful};

/// The gap between controls that belong together.
const TIGHT: f32 = space::XXS;
/// The gap between groups of controls.
const APART: f32 = space::L;
/// The hairline that sets End apart, with the room around it.
const FENCE: f32 = 2.0 * space::S + 1.0;
/// How Hint is labelled in the strip.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum HintLabel {
    WordAndKeys,
    Word,
    Icon,
}

/// What the strip draws. At normal text sizes every control is in one row.
/// A strip that is narrow for its text size is taller and has two.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct StripFit {
    one_row: bool,
    mark: bool,
    /// The state in its short words.
    short: bool,
    clock: bool,
    hint: HintLabel,
    /// The word on Resume, the one filled button of a paused strip.
    resume_word: bool,
    /// The word beside the icon that says others see something.
    presenting_word: bool,
}

/// What the strip has to show, measured in words.
struct StripParts<'a> {
    state: MeetingState,
    timer: &'a str,
    /// The sunrise button and its shortcut keys, unless this meeting only
    /// transcribes or a pause left nothing to stop.
    ask: Option<(&'a str, Option<&'a str>)>,
    /// The word that takes its place while an answer is written.
    stop: &'a str,
    /// What says that others see a window or an answer.
    presenting: Option<&'a str>,
    /// Resume while the meeting is paused.
    resume: Option<&'a str>,
    /// Cloud transcription and screen context indicators.
    extras: usize,
}

/// The strip's height for a width and text scale, as the window sets it.
fn window_height(width: f32, scale: f32) -> f32 {
    if width < NARROW_WIDTH * scale {
        72.0 + 113.0 * scale
    } else {
        128.0 * scale
    }
}

/// The room for controls and the line: from under the grip to where the
/// voices start.
fn body_height(width: f32, scale: f32) -> f32 {
    window_height(width, scale)
        - PANEL_INSET
        - COMPACT_DRAG_HEIGHT
        - horizon::strip_height(scale)
        - horizon::clearance(scale)
}

/// The height of a control row and of the line, in ems.
const ROW: f32 = 1.625;
const LINE: f32 = 1.375;

/// The gap that spreads the rows over the room they have.
fn row_gap(width: f32, scale: f32, rows: usize) -> f32 {
    let rem = 16.0 * scale;
    let free = body_height(width, scale) - (rows as f32 * ROW + LINE) * rem;
    (free / rows as f32).clamp(0.0, 10.0 * scale)
}

fn fit_strip(width: f32, scale: f32, parts: &StripParts) -> StripFit {
    let rem = 16.0 * scale;
    let icon = ROW * rem;
    let content = width - 2.0 * PANEL_INSET;
    let one_row = width >= NARROW_WIDTH * scale;
    let state = |mark: bool, short: bool, clock: bool| {
        let mark = if mark && parts.state.pulse().is_some() {
            MARK * rem + space::M
        } else {
            space::XS
        };
        // A problem has an icon.
        let alert = match parts.state.tone {
            Tone::Warning | Tone::Danger => rem + space::S,
            _ => 0.0,
        };
        let words = parts.state.words(short);
        let clock = if clock {
            space::M + heading_width(parts.timer, rem)
        } else {
            0.0
        };
        mark + alert + heading_width(words, rem) + clock
    };
    let sources = |word: bool| {
        let transport = match parts.resume {
            Some(resume) if word => small_button_width(resume, true, rem) * 1.03 + space::XS,
            _ => icon,
        };
        transport + 2.0 * (TIGHT + icon) + parts.extras as f32 * (TIGHT + icon)
    };
    let worded = |word: &str| small_button_width(word, true, rem) * 1.03;
    let ask = |label: HintLabel| match parts.ask {
        None => 0.0,
        Some(_) if label == HintLabel::Icon => icon,
        // Stop needs room too, so nothing moves when it comes.
        Some((word, keys)) => {
            let keys = keys
                .filter(|_| label == HintLabel::WordAndKeys)
                .map_or(0.0, |keys| space::S + keycap_width(keys, rem));
            (worded(word) + keys).max(worded(parts.stop))
        }
    };
    let presenting = |word: bool| match parts.presenting {
        None => 0.0,
        Some(presenting) if word => worded(presenting) + APART,
        Some(_) => icon + APART,
    };
    let fits = |state: f32, label: HintLabel, resume: bool, others: bool| {
        let state = state + presenting(others);
        if one_row {
            // Privacy, Actions, Expand and Hide, then End behind its line.
            let windows = 5.0 * icon + 3.0 * TIGHT + FENCE;
            state + sources(resume) + ask(label) + windows + 4.0 * APART <= content
        } else {
            let windows = 3.0 * icon + 2.0 * TIGHT;
            let tools = 2.0 * icon + FENCE;
            state + 2.0 * APART + windows <= content
                && sources(resume) + ask(label) + tools + 3.0 * APART <= content
        }
    };
    // The keys go first, then the mark: the state's word and the voices
    // underneath say the same. What others see keeps its word longer than
    // Hint, which people know by its icon and its place. A state that is
    // long even then says less, and the clock goes last.
    let layouts = [
        (true, HintLabel::WordAndKeys, true, true),
        (true, HintLabel::Word, true, true),
        (false, HintLabel::Word, true, true),
        (true, HintLabel::Icon, true, true),
        (false, HintLabel::Icon, true, true),
        (true, HintLabel::Icon, false, true),
        (false, HintLabel::Icon, false, true),
        (true, HintLabel::Icon, false, false),
        (false, HintLabel::Icon, false, false),
    ];
    [(false, true), (true, true), (true, false)]
        .into_iter()
        .find_map(|(short, clock)| {
            layouts
                .into_iter()
                .find(|(mark, hint, resume, others)| {
                    fits(state(*mark, short, clock), *hint, *resume, *others)
                })
                .map(|(mark, hint, resume_word, presenting_word)| StripFit {
                    one_row,
                    mark,
                    short,
                    clock,
                    hint,
                    resume_word,
                    presenting_word,
                })
        })
        .unwrap_or(StripFit {
            one_row,
            mark: false,
            short: true,
            clock: false,
            hint: HintLabel::Icon,
            resume_word: false,
            presenting_word: false,
        })
}

/// A run of the newest words. Words that can still change are `live`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Words {
    text: String,
    live: bool,
}

/// What one press beside the line does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fix {
    /// Connects every side that stopped.
    RetryStopped,
    RetryAnswer,
    /// The same for the answer behind a pinned one.
    AskAgain(AnswerGenerationId),
    CheckAccess,
}

impl Fix {
    fn label(self, language: MeetingLanguage) -> &'static str {
        match self {
            Self::RetryStopped | Self::RetryAnswer | Self::AskAgain(_) => {
                text(language, "Try again", "Повторить")
            }
            Self::CheckAccess => text(language, "Check access", "Проверить доступ"),
        }
    }
}

/// How far the answer on the line got.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Written {
    Now,
    Whole,
    /// The person stopped it.
    Stopped,
    /// It broke off, or reached the longest an answer can be.
    Partly,
}

impl Written {
    /// What the line says after the sentence. A whole answer needs no word.
    fn label(self, language: MeetingLanguage) -> Option<&'static str> {
        match self {
            Self::Now => Some(text(language, "Writing…", "Пишем…")),
            Self::Whole => None,
            Self::Stopped => Some(text(language, "Stopped", "Остановлено")),
            Self::Partly => Some(text(language, "Incomplete", "Неполный")),
        }
    }
}

/// The one line under the controls.
#[derive(Clone, Debug, PartialEq, Eq)]
enum StripLine {
    /// The newest words of the call.
    Speech {
        speaker: Option<MeetingAudioSource>,
        words: Vec<Words>,
    },
    /// The first sentence of the answer, also while the rest is written.
    Answer { sentence: String, written: Written },
    /// An answer is on its way and has no words yet.
    Writing(&'static str),
    /// What Freely is doing, or what the person can expect.
    Note(String),
    /// Something went wrong, or has to wait. `marked` when only this line
    /// says so, with a warning or, in the accent, with calm advice, and
    /// `closes` puts the message away.
    Problem {
        text: String,
        fix: Option<Fix>,
        marked: Option<Tone>,
        closes: Option<MeetingUiAction>,
    },
}

/// Why an answer failed, in one sentence.
pub(super) fn failure_reason(error: &str, language: MeetingLanguage) -> Option<String> {
    freely_desktop::answer_actions::failure_text(error, language == MeetingLanguage::Russian)
        .lines()
        .last()
        .and_then(first_sentence)
}

/// A width for reading text that is never short of the drawn one.
/// `text_width` measures medium body text, which the system font spaces
/// wider.
fn reading_width(copy: &str, rem: f32, bold: bool) -> f32 {
    let body = text_width(copy, rem);
    body / 0.875 * if bold { 1.0 } else { 0.97 }
}

/// The newest words that fit `width` points of reading text at `rem` points
/// per em, with an ellipsis where earlier ones were left out.
fn newest_words(words: &[Words], width: f32, rem: f32) -> Vec<Words> {
    let measure = |copy: &str| reading_width(copy, rem, false);
    let mut left = width - measure("… ");
    let mut fitted: Vec<Words> = Vec::new();
    let mut trimmed = false;
    'runs: for run in words.iter().rev() {
        for word in run.text.split_whitespace().rev() {
            let wide = measure(word) + measure(" ");
            if wide > left && !fitted.is_empty() {
                trimmed = true;
                break 'runs;
            }
            left -= wide;
            match fitted.first_mut().filter(|first| first.live == run.live) {
                Some(first) => first.text = format!("{word} {}", first.text),
                None => fitted.insert(
                    0,
                    Words {
                        text: word.to_owned(),
                        live: run.live,
                    },
                ),
            }
        }
    }
    if trimmed {
        if let Some(first) = fitted.first_mut() {
            first.text = format!("…{}", first.text);
        }
    }
    fitted
}

/// A message that fits `width`: all of it, its first sentence, or as many
/// words as there is room for. The tooltip keeps the rest.
fn short_message(copy: &str, width: f32, rem: f32) -> String {
    first_sentence(copy)
        .filter(|first| {
            reading_width(copy, rem, false) > width && reading_width(first, rem, false) <= width
        })
        .unwrap_or_else(|| first_words(copy, width, rem, false))
}

/// As much of a sentence as `width` points of reading text hold, cut after
/// a whole word. GPUI cuts a line that cannot wrap in the middle of a letter.
fn first_words(copy: &str, width: f32, rem: f32, bold: bool) -> String {
    let measure = |copy: &str| reading_width(copy, rem, bold);
    if measure(copy) <= width {
        return copy.to_owned();
    }
    let mut left = width - measure("…");
    let mut fitted = String::new();
    for word in copy.split_whitespace() {
        left -= measure(word) + measure(" ");
        if left < 0.0 && !fitted.is_empty() {
            break;
        }
        if !fitted.is_empty() {
            fitted.push(' ');
        }
        fitted.push_str(word);
    }
    let whole = fitted.trim_end_matches([',', '.', ':', ';', '–', '—', ' ']);
    format!("{whole}…")
}

/// The last speaker's newest words: the settled ones, then the ones that
/// can still change.
fn newest_speech(view: &PanelView) -> Option<(Option<MeetingAudioSource>, Vec<Words>)> {
    /// More than any strip shows on one line.
    const ENOUGH: usize = 400;
    let mut lines = view.session.transcript.iter().rev().filter(|line| {
        !line.text.trim().is_empty()
            && !line
                .timing
                .is_some_and(|timing| matches!(timing.detail, TranscriptDetail::Gap { .. }))
    });
    let latest = lines.next()?;
    let speaker = latest.timing.map(|timing| timing.source);
    let run = |line: &freely_mac_host::protocol::TranscriptLine| Words {
        text: line.text.trim().to_owned(),
        live: line
            .timing
            .is_some_and(|timing| matches!(timing.detail, TranscriptDetail::Interim)),
    };
    let mut words = vec![run(latest)];
    let mut length = words[0].text.chars().count();
    for line in lines.take_while(|line| line.timing.map(|timing| timing.source) == speaker) {
        if length >= ENOUGH {
            break;
        }
        length += line.text.chars().count();
        words.insert(0, run(line));
    }
    Some((speaker, words))
}

fn speaker_name(speaker: MeetingAudioSource, language: MeetingLanguage) -> &'static str {
    match speaker {
        MeetingAudioSource::Microphone => text(language, "You", "Вы"),
        MeetingAudioSource::SystemAudio => text(language, "Others", "Собеседники"),
    }
}

impl StripLine {
    /// The line as VoiceOver reads it.
    fn spoken(&self, language: MeetingLanguage) -> String {
        match self {
            Self::Speech { speaker, words } => {
                let said = words
                    .iter()
                    .map(|run| run.text.as_str())
                    .collect::<Vec<_>>()
                    .join(" ");
                match speaker {
                    Some(speaker) => format!("{}: {said}", speaker_name(*speaker, language)),
                    None => said,
                }
            }
            Self::Answer { sentence, written } => {
                let answer = format!("{}: {sentence}", text(language, "Answer", "Ответ"));
                match written.label(language) {
                    Some(label) => format!("{answer} {label}"),
                    None => answer,
                }
            }
            Self::Writing(label) => (*label).to_owned(),
            Self::Note(copy) | Self::Problem { text: copy, .. } => copy.clone(),
        }
    }
}

impl PanelView {
    /// What the strip's line says. What the person asked for comes first,
    /// its refusal or its answer: a stopped side stays marked in the row
    /// above, and must never hide the hint that was pressed meanwhile.
    fn strip_line(&self, language: MeetingLanguage) -> StripLine {
        let tr = |english, russian| text(language, english, russian);
        let note = |english, russian| StripLine::Note(tr(english, russian).to_owned());
        let session = &self.session;
        // Nothing is kept of a meeting without a word.
        let kept = |english: [&str; 2], russian: [&str; 2]| {
            let [state, kept] = match language {
                MeetingLanguage::English => english,
                MeetingLanguage::Russian => russian,
            };
            StripLine::Note(if session.transcript.is_empty() {
                state.to_owned()
            } else {
                format!("{state} {kept}")
            })
        };
        match session.status {
            SessionStatus::Stopping => return note("Ending the meeting…", "Завершаем встречу…"),
            // The answer from before the Mac slept is old news.
            SessionStatus::Paused if session.system_paused => {
                return kept(
                    [
                        "Paused because the Mac slept or was locked.",
                        "Your transcript is kept.",
                    ],
                    [
                        "Пауза: Mac спал или был заблокирован.",
                        "Транскрипт на месте.",
                    ],
                )
            }
            _ => {}
        }
        if session.is_paused() {
            // People pause to read the answer, and Resume is in the row.
            let failed = matches!(reply_problem(session), Some(SessionProblem::Answer(_)));
            if let Some(answer) = self.strip_answer(language).filter(|_| !failed) {
                return answer;
            }
        } else if let Some(problem) = self.request_problem(language) {
            return problem;
        } else if let Some(answer) = self.strip_answer(language) {
            return answer;
        }
        if session.cloud_speech_revoked {
            return kept(
                [
                    "Freely no longer hears this meeting.",
                    "Your transcript is kept.",
                ],
                [
                    "Freely больше не слышит эту встречу.",
                    "Транскрипт на месте.",
                ],
            );
        }
        if session.is_paused() {
            return kept(
                ["Freely isn't listening.", "Your transcript is kept."],
                ["Freely не слушает.", "Транскрипт на месте."],
            );
        }
        // While the other side is still heard, its words can have the line
        // back. The mark in the row stays.
        let closes = !self.nothing_is_heard();
        if let Some(stopped) = self
            .stopped_audio(language)
            .filter(|_| !closes || !self.stopped_audio_put_aside())
        {
            return StripLine::Problem {
                text: stopped.line.to_owned(),
                fix: self.retry_stopped_audio().map(|_| Fix::RetryStopped),
                marked: None,
                closes: closes.then_some(MeetingUiAction::GoOnWithoutStopped(
                    self.audio_retry_revision,
                )),
            };
        }
        let speech = newest_speech(self);
        // The person's own words must not hide that the other side is missing.
        // Put away, that leaves the line to them, and the mark in the row
        // stays. A silent call is no news yet, so it waits for the words.
        let missing = self.call_audio() == Some(CallAudio::Missing);
        if self.waiting_for_call()
            && (speech.is_none() || (missing && !self.meeting_ui.silence_put_aside))
        {
            return StripLine::Problem {
                text: tr(
                    "Nothing from the call yet. If you hear it, check Freely's access.",
                    "Звука встречи пока нет. Если вы его слышите, проверьте доступ Freely.",
                )
                .into(),
                fix: self
                    .offers_privacy_settings(MeetingAudioSource::SystemAudio)
                    .then_some(Fix::CheckAccess),
                marked: None,
                closes: speech.map(|_| MeetingUiAction::PutSilenceAside),
            };
        }
        if let Some((speaker, words)) = speech {
            return StripLine::Speech { speaker, words };
        }
        match session.status {
            SessionStatus::Recovering => note(
                "The sound was interrupted. Freely is connecting again.",
                "Звук прервался. Freely подключается снова.",
            ),
            SessionStatus::Failed => note(
                "The meeting could not start. Expand to see what to do.",
                "Не удалось начать встречу. Разверните, чтобы узнать, что делать.",
            ),
            SessionStatus::Running if session.capture_ready => note(
                "The newest words will show here.",
                "Здесь будут последние слова.",
            ),
            _ => StripLine::Note(
                self.slow_start(language)
                    .unwrap_or(tr("Getting ready to listen…", "Готовимся слушать…"))
                    .to_owned(),
            ),
        }
    }

    /// Why the last request got no answer, until the person closes it.
    fn request_problem(&self, language: MeetingLanguage) -> Option<StripLine> {
        let tr = |english, russian| text(language, english, russian);
        let session = &self.session;
        let problem =
            reply_problem(session).filter(|_| !self.meeting_ui.error_dismissed(session))?;
        let early = matches!(
            problem,
            SessionProblem::NotEnoughContext | SessionProblem::NeedsQuestion
        );
        if early && !session.transcript.is_empty() && self.meeting_ui.refusal_read(session) {
            return None;
        }
        let mut fix = None;
        let copy = match problem {
            SessionProblem::Answer(error) => {
                fix = session
                    .answer_controls
                    .retry
                    .filter(|retry| self.can_retry_answer(*retry))
                    .map(|_| Fix::RetryAnswer)
                    // The one that failed waits behind a pinned answer.
                    .or_else(|| {
                        self.meeting_ui
                            .newest()
                            .filter(|newest| self.can_request_updated_answer(*newest))
                            .map(Fix::AskAgain)
                    });
                let reason = failure_reason(error, language);
                format!(
                    "{} {}",
                    tr("The answer didn't arrive.", "Ответ не пришёл."),
                    reason.as_deref().unwrap_or(tr(
                        "Expand the panel to see why.",
                        "Разверните панель, чтобы узнать почему.",
                    ))
                )
            }
            SessionProblem::NotEnoughContext => tr(
                "Not enough conversation yet. Try again in a moment.",
                "Пока мало реплик. Повторите чуть позже.",
            )
            .to_owned(),
            SessionProblem::NeedsQuestion => tr(
                "Type a question, or wait until someone speaks.",
                "Введите вопрос или дождитесь первых реплик.",
            )
            .to_owned(),
            // The host writes these in English only. The state's tooltip has
            // its words.
            SessionProblem::Other(_) if language == MeetingLanguage::Russian => {
                "Что-то пошло не так. Подробности в развёрнутой панели.".to_owned()
            }
            SessionProblem::Other(error) => error.lines().next().unwrap_or_default().to_owned(),
            SessionProblem::SystemPause | SessionProblem::Source(..) => return None,
        };
        Some(StripLine::Problem {
            text: copy,
            fix,
            // Nothing broke when it is only too early to answer.
            marked: Some(match problem {
                SessionProblem::NotEnoughContext | SessionProblem::NeedsQuestion => Tone::Accent,
                _ => Tone::Warning,
            }),
            closes: Some(MeetingUiAction::DismissError(error_key(session))),
        })
    }

    /// The answer the strip shows: the one somebody asked for, while it is
    /// written and for as long as it takes to read its first sentence.
    fn strip_answer(&self, language: MeetingLanguage) -> Option<StripLine> {
        let session = &self.session;
        if session.transcription_only
            || !matches!(self.route, Route::Answer)
            || self.meeting_ui.line == StripLineOwner::Words
        {
            return None;
        }
        let controls = session.answer_controls;
        let writing = StripLine::Writing(text(language, "Writing an answer…", "Пишем ответ…"));
        // A pinned answer stays while a newer one is written behind it.
        if controls.stop.is_some() && controls.stop != controls.displayed && !controls.frozen {
            return Some(writing);
        }
        let now = controls.stop.is_some() && !controls.frozen;
        let written = match newest_state(session, language) {
            _ if now => Written::Now,
            _ if controls.frozen => Written::Whole,
            _ if self.answer_stopped() => Written::Stopped,
            Some(AnswerState::Partial(_) | AnswerState::Failed(_)) => Written::Partly,
            _ => Written::Whole,
        };
        match first_sentence(&session.answer) {
            Some(sentence) => Some(StripLine::Answer { sentence, written }),
            None => now.then_some(writing),
        }
    }

    /// The answer that is being written and can be stopped.
    fn strip_stop(&self) -> Option<AnswerGenerationId> {
        let writing = self.session.answer_controls.stop?;
        self.can_stop_answer(writing).then_some(writing)
    }

    /// How the strip says that others see something of this Mac.
    fn strip_presents(&self) -> Option<PresentationPhase> {
        self.presentation_status()
            .map(|status| status.phase)
            .filter(|phase| *phase != PresentationPhase::Idle)
    }

    pub(super) fn render_compact_meeting(&self, width: Pixels, cx: &Context<Self>) -> Div {
        let theme = theme();
        let language = self.settings_language();
        let tr = |english, russian| text(language, english, russian);
        let accessibility = self.accessibility.clone().map(AccessibilityFrame::new);
        let frame = accessibility.as_ref();
        let scale = self.text_scale();
        let width = f32::from(width);
        let timer = meeting_timer(self.session.elapsed_seconds);
        let paused = self.session.is_paused();
        let cloud = self.session.cloud_speech_active && !self.session.cloud_speech_revoked;
        let screen = self.screen_picker.has_automatic();
        // The strip uses the header's words and tones, so a state reads the
        // same whichever size the panel has.
        let state = self.meeting_state(language);
        let asks = !self.session.transcription_only && (!paused || self.strip_stop().is_some());
        let presents = self.strip_presents();
        let presenting = tr("Presenting", "Показ идёт");
        let hint_keys = self.hint_keys();
        let (hint_en, hint_ru) = quick_actions::HINT.short;
        let fit = fit_strip(
            width,
            scale,
            &StripParts {
                state,
                timer: &timer,
                ask: asks.then_some((tr(hint_en, hint_ru), hint_keys.as_deref())),
                stop: tr("Stop", "Остановить"),
                presenting: presents.map(|_| presenting),
                resume: paused.then(|| tr("Resume", "Продолжить")),
                extras: usize::from(cloud) + usize::from(screen),
            },
        );

        let detail = self.strip_detail(language, cloud, screen);
        let status = div()
            .flex()
            .min_w_0()
            .items_center()
            .gap(px(space::M))
            .child(
                div()
                    .id("compact-status")
                    .flex()
                    .min_w_0()
                    .items_center()
                    .gap(px(space::M))
                    // Words on the open sky start four points further in.
                    .map(|row| match state.pulse().filter(|_| fit.mark) {
                        Some(pulse) => row.child(kit::mark(theme, pulse)),
                        None => row.pl(px(space::XS)),
                    })
                    .child(state_words(theme, state.words(fit.short), state.tone))
                    .tooltip(kit::tooltip(theme, detail.clone()))
                    .relative()
                    .when_some(frame, |status, frame| {
                        status.child(frame.marker(
                            Target::Status,
                            tr("Meeting status", "Статус встречи").into(),
                            Some(detail),
                        ))
                    }),
            )
            .when(fit.clock, |row| {
                row.child(
                    clock(theme, timer.clone()).when_some(frame, |clock, frame| {
                        clock.child(frame.marker(
                            Target::MeetingTimer,
                            tr("Elapsed time", "Время встречи").into(),
                            Some(timer),
                        ))
                    }),
                )
            });

        let line = self.strip_line(language);
        // The line's own button already connects what stopped.
        let offered = matches!(
            &line,
            StripLine::Problem {
                fix: Some(Fix::RetryStopped),
                ..
            }
        );
        let sources = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(TIGHT))
            // There is nothing to pause once this meeting hears nothing more.
            .when(!self.session.cloud_speech_revoked, |row| {
                row.child(self.strip_transport(language, fit.resume_word, frame, cx))
            })
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(TIGHT))
                    .relative()
                    .when_some(frame, |row, frame| {
                        row.child(frame.marker(
                            Target::MeetingSources,
                            tr("Audio sources", "Источники звука").into(),
                            Some(sources_summary(self, language)),
                        ))
                    })
                    .children(
                        [
                            MeetingAudioSource::Microphone,
                            MeetingAudioSource::SystemAudio,
                        ]
                        .map(|source| {
                            let offered = offered && self.failed_sources().contains(&source);
                            self.strip_source(source, offered, language, frame, cx)
                        }),
                    ),
            )
            .when(cloud, |row| row.child(self.cloud_chip(language, frame, cx)))
            .when(screen, |row| row.child(screen_badge(language)));

        let ask = asks.then(|| self.strip_ask(language, fit.hint, frame, cx));
        // Others see something of this Mac, so the strip says so for as long
        // as it is true, whatever else there is to tell.
        let presents = presents.map(|phase| {
            let icon = match phase {
                PresentationPhase::Neutral => Icon::Warning,
                _ => Icon::Present,
            };
            let button = if fit.presenting_word {
                kit::button("compact-presenting", presenting).icon(icon)
            } else {
                kit::icon_button("compact-presenting", icon)
            };
            let detail = super::presentation::others(self, language).unwrap_or_default();
            let manage = tr("Manage presentation", "Управлять презентацией");
            self.bind_choice(
                button
                    .role(Role::Quiet)
                    .size(Size::Small)
                    .build(theme)
                    .when(!theme.system_colors, |button| {
                        button.text_color(rgb(match phase {
                            PresentationPhase::Neutral => theme.palette.warning,
                            _ => theme.palette.success,
                        }))
                    })
                    .tooltip(kit::tooltip(theme, format!("{detail}\n{manage}"))),
                "freely-presentation",
                &format!("{presenting}. {detail} {manage}"),
                MeetingUiAction::ManagePresentation,
                frame,
                cx,
            )
        });
        let button = |id: &'static str, glyph: Icon, label: &'static str, control| {
            self.bind_control(
                kit::icon_button(id, glyph)
                    .size(Size::Small)
                    .build(theme)
                    .tooltip(kit::tooltip(theme, label)),
                label,
                Ok(control),
                frame,
                cx,
            )
        };
        let expand = button(
            "compact-expand",
            Icon::Expand,
            tr("Expand", "Развернуть"),
            MeetingPanelControl::Expand,
        );
        let hide = button(
            "compact-hide",
            Icon::Hide,
            tr("Hide", "Скрыть"),
            MeetingPanelControl::Hide,
        );
        let privacy = self.privacy_pill(frame, PrivacyWords::Icon, cx);
        let actions = self.strip_actions(language, frame, cx);
        // End is the one press that cannot be taken back lightly, so it
        // never sits right beside another tool.
        let end = div()
            .flex()
            .flex_none()
            .items_center()
            .child(
                div()
                    .flex_none()
                    .mx(px(space::S))
                    .w(px(1.))
                    .h(rems(1.))
                    .bg(theme.hairline()),
            )
            .child(self.strip_end(language, frame, cx));
        let row = || {
            div()
                .flex()
                .flex_none()
                .h(rems(ROW))
                .items_center()
                .gap(px(APART))
                .min_w_0()
        };
        let tools = || div().flex().flex_none().items_center().gap(px(TIGHT));
        let rows = if fit.one_row {
            vec![row()
                .child(status)
                .child(sources)
                .children(presents)
                .child(div().flex_1())
                .children(ask)
                .child(
                    tools()
                        .child(privacy)
                        .child(actions)
                        .child(expand)
                        .child(hide)
                        .child(end),
                )]
        } else {
            vec![
                row()
                    .child(status)
                    .children(presents)
                    .child(div().flex_1())
                    .child(tools().child(privacy).child(expand).child(hide)),
                row()
                    .child(sources)
                    .child(div().flex_1())
                    .children(ask)
                    .child(tools().child(actions).child(end)),
            ]
        };
        let gap = row_gap(width, scale, rows.len());
        panel_surface()
            .gap_0()
            .child(self.drag_grip(COMPACT_DRAG_HEIGHT))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .gap(px(gap))
                    .children(rows)
                    .child(self.render_line(line, width, language, frame, cx)),
            )
    }

    /// The state's full sentence, any problem behind it and the indicators,
    /// for the tooltip and VoiceOver.
    fn strip_detail(&self, language: MeetingLanguage, cloud: bool, screen: bool) -> String {
        let tr = |english, russian| text(language, english, russian);
        let mut detail = self.header_status(language);
        if self.waiting_for_call() {
            let missing = tr("No call audio yet", "Звука встречи пока нет");
            detail = format!("{detail} · {missing}");
        }
        let problem = match session_problem(&self.session) {
            Some(SessionProblem::SystemPause) => Some(
                tr(
                    "Paused for sleep or screen lock. Resume when you are ready.",
                    "Пауза из-за сна или блокировки экрана. Продолжите, когда будете готовы.",
                )
                .to_owned(),
            ),
            Some(SessionProblem::Source(..)) => self
                .stopped_audio(language)
                .map(|stopped| stopped.line.to_owned()),
            Some(SessionProblem::Answer(error)) => {
                Some(freely_desktop::answer_actions::failure_text(
                    error,
                    language == MeetingLanguage::Russian,
                ))
            }
            Some(SessionProblem::Other(error)) => Some(error.to_owned()),
            _ => None,
        };
        let screen =
            screen.then(|| tr("Screen context is on", "Контекст экрана включён").to_owned());
        for more in [
            problem,
            source_help(self, language).map(str::to_owned),
            cloud.then(|| self.cloud_label(language)),
            screen,
        ]
        .into_iter()
        .flatten()
        {
            detail.push('\n');
            detail.push_str(&more);
        }
        detail
    }

    fn strip_transport(
        &self,
        language: MeetingLanguage,
        word: bool,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let theme = theme();
        let tr = |english, russian| text(language, english, russian);
        let paused = self.session.is_paused();
        let (action, target, glyph, label) = if paused {
            (
                MeetingAudioAction::Resume,
                Target::MeetingResume,
                Icon::Play,
                tr("Resume meeting", "Продолжить встречу"),
            )
        } else {
            (
                MeetingAudioAction::Pause,
                Target::MeetingPause,
                Icon::Pause,
                tr("Pause meeting", "Пауза встречи"),
            )
        };
        let control = self.meeting_audio_control(action);
        let reason = control.is_none().then(|| {
            let (en, ru) = self.transport_blocker();
            tr(en, ru)
        });
        let button = if paused && word {
            kit::button("pause", tr("Resume", "Продолжить")).icon(glyph)
        } else {
            kit::icon_button("pause", glyph)
        };
        let button = button
            .role(if paused { Role::Primary } else { Role::Quiet })
            .size(Size::Small)
            .disabled(control.is_none())
            .build(theme)
            .when(paused && word, |button| button.mr(px(space::XS)))
            .tooltip(kit::tooltip(
                theme,
                match reason {
                    Some(reason) => format!("{label}\n{reason}"),
                    None => label.to_owned(),
                },
            ));
        let control = match (control, reason) {
            (Some(control), _) => Ok(MeetingPanelControl::Audio(control)),
            (None, reason) => Err((target, reason.unwrap_or_default())),
        };
        self.bind_control(button, label, control, frame, cx)
    }

    /// One side of the call as a switch: in the colour of its bars while it
    /// is heard, crossed out and muted while it is not. A failed side is
    /// marked and connects again. `offered` when the line has that button.
    fn strip_source(
        &self,
        source: MeetingAudioSource,
        offered: bool,
        language: MeetingLanguage,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let theme = theme();
        let p = theme.palette;
        let tr = |english, russian| text(language, english, russian);
        let activity = source_activity(&self.session, source);
        let failed = self.failed_sources().contains(&source);
        let paused = activity == AudioSourceActivity::Paused;
        // A side that is not heard now is crossed out, also when the whole
        // meeting is paused, as in the meeting's own footer.
        let silent = paused
            || failed
            || matches!(
                activity,
                AudioSourceActivity::Off | AudioSourceActivity::Unavailable
            );
        let (id, on, off, voice, name, targets) = match source {
            MeetingAudioSource::Microphone => (
                "source-microphone",
                Icon::Microphone,
                Icon::MicrophoneOff,
                p.accent,
                tr("Microphone (You)", "Микрофон (Вы)"),
                (Target::MicrophonePause, Target::MicrophoneResume),
            ),
            MeetingAudioSource::SystemAudio => (
                "source-meeting-audio",
                Icon::CallAudio,
                Icon::CallAudioOff,
                p.voice,
                tr("Meeting audio (Others)", "Звук встречи (Собеседники)"),
                (Target::SystemAudioPause, Target::SystemAudioResume),
            ),
        };
        let state = super::audio::audio_activity(activity, language);
        let retry = self.meeting_audio_retry_control(source);
        let control = match retry {
            Some(retry) if failed => Some(MeetingPanelControl::RetryAudio(retry)),
            _ => self
                .session
                .source_action(source)
                .and_then(|action| self.meeting_audio_control(action))
                .map(MeetingPanelControl::Audio),
        };
        let named = |action: SourceAction| {
            let (en, ru) = action.name(source);
            tr(en, ru)
        };
        let label = if failed {
            named(SourceAction::Retry)
        } else if paused {
            named(SourceAction::Resume)
        } else {
            named(SourceAction::Pause)
        };
        let reason = control.is_none().then(|| {
            let (en, ru) = if self.session.system_paused {
                (
                    "Paused for sleep or screen lock",
                    "Пауза из-за сна или блокировки экрана",
                )
            } else if self.session.is_paused() {
                ("Resume the meeting first", "Сначала продолжите встречу")
            } else if activity == AudioSourceActivity::Off {
                ("Off for this meeting", "Выключен для этой встречи")
            } else {
                self.transport_blocker()
            };
            tr(en, ru)
        });
        let tip = match reason {
            Some(reason) => format!("{name} · {state}\n{reason}"),
            None => format!("{label}\n{name} · {state}"),
        };
        let glyph = if silent { off } else { on };
        // A side without any sound is as amber here as in the footer.
        let color = if failed || matches!(source_side(self, source), SourceSide::Trouble(_)) {
            p.warning
        } else if silent {
            p.muted
        } else {
            voice
        };
        let button = kit::icon_button(id, glyph)
            .size(Size::Small)
            .disabled(control.is_none())
            .build(theme)
            .when(control.is_some() && !theme.system_colors, |button| {
                button.text_color(rgb(color))
            })
            .tooltip(kit::tooltip(theme, tip))
            .relative();
        // A side that is off cannot be paused at all, so its node is named
        // by its state.
        let still = if silent && !paused {
            format!("{name} · {state}")
        } else {
            label.to_owned()
        };
        let target = if paused { targets.1 } else { targets.0 };
        match control {
            Some(control) => button
                .on_click(cx.listener(move |view, _, _, _| {
                    let _ = view.send.send(control.message());
                }))
                .when_some(frame, |button, frame| {
                    if offered {
                        button.child(
                            frame
                                .marker(target, still, reason.map(str::to_owned))
                                .into_any_element(),
                        )
                    } else {
                        button.child(
                            frame
                                .meeting_panel_marker(label, control, None)
                                .into_any_element(),
                        )
                    }
                }),
            None => button.when_some(frame, |button, frame| {
                button.child(frame.marker(target, still, reason.map(str::to_owned)))
            }),
        }
    }

    fn strip_actions(
        &self,
        language: MeetingLanguage,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let theme = theme();
        let label = text(language, "Actions", "Действия");
        let ready = self.can_collapse_meeting();
        self.bind_control(
            kit::icon_button("open-actions", Icon::Command)
                .size(Size::Small)
                .disabled(!ready)
                .build(theme)
                .tooltip(kit::tooltip(theme, format!("{label} · ⌘K"))),
            label,
            if ready {
                Ok(MeetingPanelControl::Actions)
            } else {
                Err((
                    Target::OpenActions,
                    text(language, "Not available right now", "Сейчас недоступно"),
                ))
            },
            frame,
            cx,
        )
    }

    fn strip_end(
        &self,
        language: MeetingLanguage,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let theme = theme();
        let label = text(language, "End meeting…", "Завершить встречу…");
        self.bind_control(
            kit::icon_button("end", Icon::End)
                .icon_ink(theme.palette.danger)
                .size(Size::Small)
                .build(theme)
                .tooltip(kit::tooltip(theme, label)),
            label,
            Ok(MeetingPanelControl::End),
            frame,
            cx,
        )
    }

    /// The one sunrise button. It asks for a hint, and stops the answer that
    /// is being written.
    fn strip_ask(
        &self,
        language: MeetingLanguage,
        label: HintLabel,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let theme = theme();
        let tr = |english, russian| text(language, english, russian);
        let build = |glyph: Icon, word: &'static str, role: Role, ready: bool| {
            let button = match label {
                HintLabel::Icon => kit::icon_button("compact-hint", glyph),
                _ => kit::button("compact-hint", word).icon(glyph),
            };
            button.role(role).size(Size::Small).disabled(!ready)
        };
        if let Some(generation) = self.strip_stop() {
            let name = tr("Stop answer", "Остановить ответ");
            let control = AnswerControl::Stop(generation);
            return build(Icon::Stop, tr("Stop", "Остановить"), Role::Insight, true)
                .build(theme)
                .rounded_full()
                .tooltip(kit::tooltip(theme, name))
                .relative()
                .on_click(cx.listener(move |view, _, _, _| {
                    let _ = view.send.send(control.message());
                }))
                .when_some(frame, |button, frame| {
                    button.child(frame.answer_marker(name, control))
                });
        }
        let ready = self.can_quick_actions();
        let (en, ru) = quick_actions::HINT.label;
        let title = tr(en, ru);
        let keys = self.hint_keys();
        let reason = (!ready).then(|| {
            let (en, ru) = self.question_blocker();
            tr(en, ru)
        });
        let tip = match (&keys, reason) {
            (_, Some(reason)) => format!("{title}\n{reason}"),
            (Some(keys), None) => format!("{title} · {keys}"),
            (None, None) => title.to_owned(),
        };
        let (short_en, short_ru) = quick_actions::HINT.short;
        let button = build(
            Icon::Hint,
            tr(short_en, short_ru),
            Role::InsightPrimary,
            ready,
        )
        .shortcut_when(
            keys.filter(|_| label == HintLabel::WordAndKeys)
                .filter(|_| ready),
        )
        .build(theme)
        .rounded_full()
        .tooltip(kit::tooltip(theme, tip));
        // The strip and the expanded composer never draw together, so each
        // owns its Hint control.
        match reason {
            None => self.bind_hint(button, title.to_owned(), frame, cx),
            Some(reason) => button.relative().when_some(frame, |button, frame| {
                button.child(frame.marker(
                    Target::Hint,
                    self.hint_accessible_label(language),
                    Some(reason.to_owned()),
                ))
            }),
        }
    }

    fn render_line(
        &self,
        line: StripLine,
        width: f32,
        language: MeetingLanguage,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Div {
        let theme = theme();
        let p = theme.palette;
        let tr = |english, russian| text(language, english, russian);
        let rem = 16.0 * self.text_scale();
        let spoken = line.spoken(language);
        let glyph = |icon: Icon, color: u32| {
            icon_sized(icon, rems(1.))
                .flex_none()
                .text_color(rgb(color))
        };
        let content_width = width - 2.0 * PANEL_INSET - space::XS;
        // `beside` is the room that the icon and the buttons take.
        let copy = |copy: String, color: u32, beside: f32, bold: bool| {
            div()
                .id("compact-line")
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_color(rgb(color))
                .when(bold, |line| line.font_weight(FontWeight::SEMIBOLD))
                .child(if bold {
                    first_words(&copy, content_width - beside, rem, true)
                } else {
                    short_message(&copy, content_width - beside, rem)
                })
                .tooltip(kit::tooltip(theme, copy))
        };
        let icon_width = rem + space::M;
        // A button in the line is as tall as the line, so it stays clear of
        // the voices.
        let small = |button: kit::Button| {
            button
                .size(Size::Small)
                .build(theme)
                .min_h(rems(LINE))
                .h(rems(LINE))
        };
        // As wide as the buttons in the row, so their middles line up.
        let square = |button: kit::Button| small(button).w(rems(ROW));
        let cross = ROW * rem + space::M;
        let back = || {
            let label = tr("Back to the conversation", "Вернуться к разговору");
            self.bind_control(
                square(kit::icon_button("compact-conversation", Icon::Close))
                    .tooltip(kit::tooltip(theme, label)),
                label,
                Ok(MeetingPanelControl::SelectRoute(Route::Transcript)),
                frame,
                cx,
            )
        };
        let quiet_word = |word: &'static str| {
            div()
                .flex_none()
                .text_size(type_scale::body())
                .text_color(rgb(p.muted))
                .child(word)
        };
        let row = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(space::M))
            .h(rems(LINE))
            // Words on the open sky start four points further in.
            .pl(px(space::XS))
            .text_size(type_scale::reading())
            .line_height(rems(LINE));
        // VoiceOver reads the line on request. It is not announced, so
        // partial speech never interrupts.
        let content = div()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(space::M))
            .relative()
            .when_some(frame, |row, frame| {
                row.child(frame.marker(
                    Target::CompactLatest,
                    tr("Latest line", "Последняя реплика").into(),
                    Some(spoken),
                ))
            });
        // An answer that arrived while the conversation has the line waits
        // for the person to look at it.
        let news = tr("New answer", "Новый ответ");
        let kept = tr("Show the answer", "Показать ответ");
        let written = !self.session.transcription_only
            && !self.session.answer_controls.frozen
            && self.session.answer_controls.stop.is_none()
            && !self.session.answer.trim().is_empty();
        let fresh = written && self.meeting_ui.unseen_answer;
        // One that was read leaves its sunrise there, and the line to the
        // conversation.
        let mark = if fresh {
            Some((
                small(
                    kit::button("compact-new-answer", news)
                        .role(Role::Insight)
                        .icon(Icon::Hint),
                ),
                news,
                small_button_width(news, true, rem) + space::M,
            ))
        } else {
            written.then(|| {
                (
                    square(kit::icon_button("compact-answer", Icon::Hint))
                        .text_color(rgb(p.insight))
                        .tooltip(kit::tooltip(theme, kept)),
                    kept,
                    cross,
                )
            })
        };
        let news = mark.as_ref().map_or(0.0, |(_, _, width)| *width);
        let unseen = mark.map(|(button, label, _)| {
            self.bind_control(
                button,
                label,
                Ok(MeetingPanelControl::SelectRoute(Route::Answer)),
                frame,
                cx,
            )
        });
        match line {
            StripLine::Speech { speaker, words } => {
                // Where the name would take a large part of the line, the
                // side's icon says who speaks.
                let spelled = |name: &str| text_width(name, rem) * 1.03 / 0.875;
                let speaker = speaker.map(|speaker| {
                    let name = speaker_name(speaker, language);
                    let (color, icon) = match speaker {
                        MeetingAudioSource::Microphone => (p.accent, Icon::Microphone),
                        MeetingAudioSource::SystemAudio => (p.voice, Icon::CallAudio),
                    };
                    if spelled(name) > 0.25 * content_width {
                        (glyph(icon, color).into_any_element(), rem)
                    } else {
                        let words = div()
                            .flex_none()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(color))
                            .child(name);
                        (words.into_any_element(), spelled(name))
                    }
                });
                let used = speaker.as_ref().map_or(0.0, |(_, wide)| wide + space::M)
                    + news
                    // The caret after words that can still change.
                    + space::S;
                let shown = newest_words(&words, content_width - used, rem);
                let live = shown.last().is_some_and(|run| run.live);
                row.child(
                    content.children(speaker.map(|(name, _)| name)).child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .gap(rems(0.28))
                            .children(shown.into_iter().map(|run| {
                                div()
                                    .flex_none()
                                    .text_color(rgb(if run.live { p.accent } else { p.ink }))
                                    .child(run.text)
                            }))
                            .when(live, |words| {
                                words.child(
                                    div()
                                        .flex_none()
                                        .w(px(2.))
                                        .h(rems(1.125))
                                        .rounded_full()
                                        .bg(rgb(p.accent)),
                                )
                            }),
                    ),
                )
                .children(unseen)
            }
            StripLine::Answer { sentence, written } => {
                let label = tr("Read the answer", "Читать ответ");
                let state = written.label(language);
                let stated = state.map_or(0.0, |state| text_width(state, rem) + space::M);
                if written == Written::Now {
                    let room = icon_width + stated;
                    return row
                        .child(
                            content
                                .child(glyph(Icon::Hint, p.insight))
                                .child(copy(sentence, p.ink, room, true)),
                        )
                        .children(state.map(quiet_word));
                }
                let copied = self.answer_control(AnswerAction::Copy);
                let spelled = small_button_width(label, true, rem) + TIGHT;
                let beside =
                    icon_width + stated + cross + copied.map_or(0.0, |_| ROW * rem + TIGHT);
                // The answer's own words need the line more than the label
                // does. Without its words a chevron opens the panel.
                let words = reading_width(&sentence, rem, true) + beside + spelled <= content_width;
                let beside = beside + if words { spelled } else { ROW * rem + TIGHT };
                let read = if words {
                    small(
                        kit::button("compact-read-answer", label)
                            .role(Role::Quiet)
                            .trailing(Icon::ChevronRight),
                    )
                } else {
                    square(kit::icon_button("compact-read-answer", Icon::ChevronRight))
                        .tooltip(kit::tooltip(theme, label))
                };
                let copied = copied.map(|control| {
                    let (en, ru) = if self.just_copied(Copied::Answer) {
                        Copied::WORD
                    } else {
                        AnswerAction::Copy.name()
                    };
                    let name = tr(en, ru);
                    square(kit::icon_button(
                        "compact-copy-answer",
                        self.copy_icon(Copied::Answer),
                    ))
                    .tooltip(kit::tooltip(theme, name))
                    .relative()
                    .on_click(cx.listener(move |view, _, _, _| {
                        let _ = view.send.send(control.message());
                    }))
                    .when_some(frame, |button, frame| {
                        button.child(frame.answer_marker(name, control))
                    })
                });
                row.child(
                    content
                        .child(glyph(Icon::Hint, p.insight))
                        .child(copy(sentence, p.ink, beside, true)),
                )
                .children(state.map(quiet_word))
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(TIGHT))
                        .children(copied)
                        .child(self.bind_choice(
                            read,
                            "freely-compact-read-answer",
                            label,
                            MeetingUiAction::ReadAnswer,
                            frame,
                            cx,
                        ))
                        .child(back()),
                )
            }
            StripLine::Writing(label) => row.child(
                content
                    .child(kit::spinner(theme, "compact-writing"))
                    .child(copy(label.to_owned(), p.insight, icon_width, true)),
            ),
            StripLine::Note(note) => row
                .child(content.child(copy(note, p.muted, news, false)))
                .children(unseen),
            StripLine::Problem {
                text: problem,
                fix,
                marked,
                closes,
            } => {
                let dismiss = closes.map(|close| {
                    let label = tr("Dismiss", "Закрыть");
                    self.bind_choice(
                        square(kit::icon_button("compact-dismiss", Icon::Close))
                            .tooltip(kit::tooltip(theme, label)),
                        "freely-dismiss-error",
                        label,
                        close,
                        frame,
                        cx,
                    )
                });
                // A problem that lasts already marks the state in the first
                // row, so the line only explains it.
                let mark = marked.map(|tone| match tone {
                    Tone::Accent => glyph(Icon::Info, p.muted),
                    _ => glyph(Icon::Warning, p.warning),
                });
                let beside = mark.as_ref().map_or(0.0, |_| icon_width)
                    + dismiss.as_ref().map_or(0.0, |_| cross);
                // What happened matters more than the word on the button.
                let least =
                    first_sentence(&problem).map_or(0.0, |first| reading_width(&first, rem, false));
                let spelled = fix.map_or(0.0, |fix| {
                    small_button_width(fix.label(language), true, rem) + space::M
                });
                let words = least + beside + spelled <= content_width;
                let beside = match fix {
                    None => beside,
                    Some(_) if words => beside + spelled,
                    Some(_) => beside + cross,
                };
                let fix =
                    fix.and_then(|fix| self.strip_fix(fix, words, language, &small, frame, cx));
                row.child(
                    content
                        .children(mark)
                        .child(copy(problem, p.ink, beside, false)),
                )
                .children(fix)
                .children(dismiss)
            }
        }
    }

    /// The button that fixes what the line says, with its `words` or as an
    /// icon.
    fn strip_fix(
        &self,
        fix: Fix,
        words: bool,
        language: MeetingLanguage,
        small: &dyn Fn(kit::Button) -> Stateful<Div>,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Option<Stateful<Div>> {
        let label = fix.label(language);
        let build = |id: &'static str, glyph: Icon| {
            if words {
                small(kit::button(id, label).icon(glyph))
            } else {
                small(kit::icon_button(id, glyph))
                    .w(rems(ROW))
                    .tooltip(kit::tooltip(theme(), label))
            }
        };
        Some(match fix {
            Fix::RetryStopped => self.bind_control(
                build("compact-retry-source", Icon::Retry),
                label,
                Ok(self.retry_stopped_audio()?),
                frame,
                cx,
            ),
            Fix::RetryAnswer => {
                let control = AnswerControl::Retry(self.session.answer_controls.retry?);
                build("compact-retry-answer", Icon::Retry)
                    .relative()
                    .on_click(cx.listener(move |view, _, _, _| {
                        let _ = view.send.send(control.message());
                    }))
                    .when_some(frame, |button, frame| {
                        button.child(frame.answer_marker(label, control))
                    })
            }
            Fix::AskAgain(answer) => self.bind_control(
                build("compact-retry-answer", Icon::Retry),
                label,
                Ok(MeetingPanelControl::RequestUpdatedAnswer(answer)),
                frame,
                cx,
            ),
            Fix::CheckAccess => self.bind_choice(
                build("compact-check-access", Icon::External),
                "freely-compact-check-access",
                label,
                MeetingUiAction::OpenPrivacySettings(MeetingAudioSource::SystemAudio),
                frame,
                cx,
            ),
        })
    }
}

/// Screen context is a state here, not a control: Expand turns it off, and
/// the status value tells VoiceOver that it is on.
fn screen_badge(language: MeetingLanguage) -> Stateful<Div> {
    let theme = theme();
    div()
        .id("compact-screen-context")
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(Size::Small.height())
        .text_color(rgb(theme.palette.accent))
        .child(icon_sized(Icon::Screen, rems(0.875)))
        .tooltip(kit::tooltip(
            theme,
            text(
                language,
                "Screen context is on. Expand to turn it off.",
                "Контекст экрана включён. Разверните, чтобы выключить.",
            ),
        ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::tests::active_panel;
    use freely_mac_host::protocol::{AudioSourceRetry, SessionSnapshot, TranscriptLine};

    const LANGUAGES: [MeetingLanguage; 2] = [MeetingLanguage::English, MeetingLanguage::Russian];

    fn state(label: &'static str, tone: Tone) -> MeetingState {
        MeetingState {
            label,
            short: label,
            tone,
            live: true,
        }
    }

    fn parts<'a>(language: MeetingLanguage, paused: bool, asks: bool) -> StripParts<'a> {
        let tr = |english, russian| text(language, english, russian);
        StripParts {
            state: state(
                if paused {
                    tr("Paused", "Пауза")
                } else {
                    tr("Listening", "Слушаю")
                },
                Tone::Accent,
            ),
            timer: "42:10",
            ask: (asks && !paused).then_some((tr("Hint", "Подсказать"), Some("⌥␣"))),
            stop: tr("Stop", "Остановить"),
            presenting: None,
            resume: paused.then(|| tr("Resume", "Продолжить")),
            extras: 0,
        }
    }

    #[test]
    fn the_usual_strip_is_one_row_with_every_word() {
        for language in LANGUAGES {
            for paused in [false, true] {
                let fit = fit_strip(720., 1., &parts(language, paused, true));
                assert!(fit.one_row && fit.mark && fit.resume_word, "{language:?}");
                assert_eq!(fit.hint, HintLabel::WordAndKeys, "{language:?}");
            }
        }
    }

    #[test]
    fn a_smaller_strip_drops_the_mark_before_the_word_on_hint() {
        let fit = fit_strip(520., 1., &parts(MeetingLanguage::English, false, true));
        assert!(fit.one_row && !fit.mark);
        assert_eq!(fit.hint, HintLabel::Word);
        // Two rows have room for everything again.
        let fit = fit_strip(720., 2., &parts(MeetingLanguage::English, false, true));
        assert!(!fit.one_row && fit.mark);
        assert_eq!(fit.hint, HintLabel::WordAndKeys);
        // A long state in the smallest strip still leaves every control.
        let long = StripParts {
            state: state("Waiting for audio", Tone::Warning),
            timer: "1:12:34",
            extras: 2,
            ..parts(MeetingLanguage::English, false, true)
        };
        assert_eq!(fit_strip(520., 1.15, &long).hint, HintLabel::Icon);
    }

    #[test]
    fn a_long_state_says_less_before_the_clock_goes() {
        for (state, short) in [
            ("Microphone stopped", "Microphone"),
            ("Микрофон остановлен", "Микрофон"),
        ] {
            let stopped = StripParts {
                state: MeetingState {
                    label: state,
                    short,
                    tone: Tone::Warning,
                    live: true,
                },
                ..parts(MeetingLanguage::English, false, true)
            };
            assert!(!fit_strip(720., 1., &stopped).short, "{state}");
            for (width, scale) in [(520., 1.), (720., 2.)] {
                let fit = fit_strip(width, scale, &stopped);
                assert!(fit.clock, "{state} at {width} and {scale}");
            }
            assert!(fit_strip(520., 1., &stopped).short, "{state}");
        }
    }

    #[test]
    fn what_others_see_has_its_word_in_the_row() {
        for language in LANGUAGES {
            let presenting = StripParts {
                presenting: Some(text(language, "Presenting", "Показ идёт")),
                ..parts(language, false, true)
            };
            for (width, scale) in [(720., 1.), (720., 1.25), (1100., 2.)] {
                let fit = fit_strip(width, scale, &presenting);
                assert!(fit.presenting_word, "{language:?} {width} at {scale}");
                assert!(fit.clock && !fit.short, "{language:?} {width} at {scale}");
            }
            // The smallest strip has room for its icon.
            for (width, scale) in [(520., 1.), (520., 2.)] {
                let fit = fit_strip(width, scale, &presenting);
                assert!(fit.clock || scale > 1., "{language:?} {width} at {scale}");
            }
        }
    }

    #[test]
    fn the_rows_and_the_line_stay_above_the_voices() {
        for scale in [1.0, 1.15, 1.25, 1.5, 1.75, 2.0] {
            for width in [520.0, 720.0, 1100.0] {
                let rows = if width >= NARROW_WIDTH * scale { 1 } else { 2 };
                let used = (rows as f32 * ROW + LINE) * 16.0 * scale
                    + rows as f32 * row_gap(width, scale, rows);
                assert!(
                    used <= body_height(width, scale) + 0.01,
                    "{width} at {scale}: {used} of {}",
                    body_height(width, scale)
                );
            }
        }
    }

    #[test]
    fn a_russian_line_never_quotes_an_english_failure() {
        let reason = |error, language| failure_reason(error, language).unwrap();
        let busy = "The service is busy. Try again in a moment.";
        assert_eq!(
            reason(busy, MeetingLanguage::English),
            "The service is busy."
        );
        assert_eq!(reason(busy, MeetingLanguage::Russian), "Сервис занят.");
        assert_eq!(
            reason("Quota 7 exceeded.", MeetingLanguage::Russian),
            "Что-то пошло не так."
        );
    }

    #[test]
    fn the_newest_words_win_when_the_line_is_short() {
        let words = [
            Words {
                text: "one two three four five six seven eight".into(),
                live: false,
            },
            Words {
                text: "nine ten".into(),
                live: true,
            },
        ];
        let all = newest_words(&words, 2000., 16.);
        assert_eq!(all, words);
        let some = newest_words(&words, 160., 16.);
        assert!(some[0].text.starts_with('…'));
        assert_eq!(some.last(), words.last());
        // One word is always shown, however narrow the strip is.
        assert_eq!(newest_words(&words, 1., 16.)[0].text, "…ten");
    }

    #[test]
    fn a_long_sentence_ends_after_a_whole_word() {
        let sentence = "Rolling back takes about ten minutes, and nothing is lost.";
        assert_eq!(first_words(sentence, 2000., 16., true), sentence);
        assert_eq!(
            first_words(sentence, 330., 16., true),
            "Rolling back takes about ten minutes…"
        );
        assert_eq!(first_words(sentence, 1., 16., true), "Rolling…");
        // A message ends after its first sentence rather than inside of one.
        let message = "Freely can't hear you. Check the microphone, then try again.";
        assert_eq!(short_message(message, 2000., 16.), message);
        assert_eq!(short_message(message, 300., 16.), "Freely can't hear you.");
        assert_eq!(short_message(message, 100., 16.), "Freely…");
    }

    fn running() -> SessionSnapshot {
        SessionSnapshot {
            status: SessionStatus::Running,
            capture_ready: true,
            ..Default::default()
        }
    }

    fn strip(session: SessionSnapshot) -> PanelView {
        let mut view = active_panel(session);
        view.compact_meeting = true;
        view.route = Route::Answer;
        // Somebody asked for the answer.
        view.meeting_ui.line = StripLineOwner::Answer;
        view
    }

    #[test]
    fn a_problem_outranks_the_answer_and_the_answer_outranks_the_words() {
        let mut view = strip(running());
        let line = |view: &PanelView| view.strip_line(MeetingLanguage::English);
        assert!(matches!(line(&view), StripLine::Note(_)));
        view.session.transcript = vec![TranscriptLine {
            source: "You".into(),
            text: "We ship on Friday.".into(),
            scene: None,
            timing: None,
        }];
        assert!(matches!(line(&view), StripLine::Speech { .. }));
        view.session.answer = "We can move it. Here is how.".into();
        assert_eq!(
            line(&view),
            StripLine::Answer {
                sentence: "We can move it.".into(),
                written: Written::Whole
            }
        );
        // Going back to the conversation shows the words again.
        view.route = Route::Transcript;
        assert!(matches!(line(&view), StripLine::Speech { .. }));
        view.route = Route::Answer;
        view.session.error =
            Some("There is not enough finalized conversation for this action yet.".into());
        assert!(matches!(
            line(&view),
            StripLine::Problem {
                fix: None,
                closes: Some(MeetingUiAction::DismissError(_)),
                ..
            }
        ));
        view.meeting_ui.dismissed_error = crate::view::ShownError::of(&view.session);
        assert!(matches!(line(&view), StripLine::Answer { .. }));
        // People pause to read the answer. One from before the Mac slept is
        // old news, and so is one that failed.
        view.session.error = None;
        view.session.status = SessionStatus::Paused;
        assert!(matches!(line(&view), StripLine::Answer { .. }));
        view.session.system_paused = true;
        assert!(matches!(line(&view), StripLine::Note(_)));
        view.session.system_paused = false;
        view.session.error = Some("The provider failed".into());
        view.session.generation_status = "The provider failed".into();
        assert!(matches!(line(&view), StripLine::Note(_)));
        view.session.error = None;
        view.session.answer.clear();
        assert!(matches!(line(&view), StripLine::Note(_)));
    }

    #[test]
    fn my_own_words_do_not_hide_that_the_call_is_not_heard() {
        let line = |view: &PanelView| view.strip_line(MeetingLanguage::English);
        let mut view = strip(SessionSnapshot {
            elapsed_seconds: 60,
            microphone_activity: AudioSourceActivity::Medium,
            system_audio_activity: AudioSourceActivity::NoAudio,
            transcript: vec![TranscriptLine {
                source: "You".into(),
                text: "Can you hear me?".into(),
                scene: None,
                timing: None,
            }],
            ..running()
        });
        view.system_audio_seen = false;
        assert!(matches!(
            line(&view),
            StripLine::Problem {
                closes: Some(MeetingUiAction::PutSilenceAside),
                ..
            }
        ));
        // Put away, the words have the line again.
        view.meeting_ui.silence_put_aside = true;
        assert!(matches!(line(&view), StripLine::Speech { .. }));
        // Without words there is nothing to give the line to.
        view.session.transcript.clear();
        assert!(matches!(
            line(&view),
            StripLine::Problem { closes: None, .. }
        ));
        // A call in which nobody has spoken yet leaves the line to the words.
        view.meeting_ui.silence_put_aside = false;
        view.session.system_audio_activity = AudioSourceActivity::Quiet;
        view.session.transcript = vec![TranscriptLine {
            source: "You".into(),
            text: "Can you hear me?".into(),
            scene: None,
            timing: None,
        }];
        assert!(matches!(line(&view), StripLine::Speech { .. }));
    }

    #[test]
    fn a_lasting_trouble_never_hides_what_was_asked_for() {
        let line = |view: &PanelView| view.strip_line(MeetingLanguage::English);
        let id = uuid::Uuid::new_v4().to_string();
        let retry = |source| AudioSourceRetry {
            source,
            session_id: id.clone(),
        };
        let mut view = strip(SessionSnapshot {
            diagnostics_session_id: Some(id.clone()),
            microphone_activity: AudioSourceActivity::Unavailable,
            system_audio_activity: AudioSourceActivity::Low,
            audio_source_retries: vec![retry(MeetingAudioSource::Microphone)],
            error: Some("Local microphone: no input device".into()),
            transcript: vec![TranscriptLine {
                source: "Others".into(),
                text: "Can we move the date?".into(),
                scene: None,
                timing: None,
            }],
            ..running()
        });
        // One stopped side can be put away, and the other is shown again.
        assert!(matches!(
            line(&view),
            StripLine::Problem {
                marked: None,
                fix: Some(Fix::RetryStopped),
                closes: Some(MeetingUiAction::GoOnWithoutStopped(_)),
                ..
            }
        ));
        view.put_stopped_audio_aside(view.audio_retry_revision);
        assert!(matches!(line(&view), StripLine::Speech { .. }));
        view.meeting_ui.went_on_without.clear();
        // The hint that was pressed meanwhile has the line, and so has the
        // reason why there is none.
        view.session.answer = "We can move it to Friday.".into();
        assert!(matches!(line(&view), StripLine::Answer { .. }));
        view.session.error =
            Some("There is not enough finalized conversation for this action yet.".into());
        assert!(matches!(
            line(&view),
            StripLine::Problem {
                marked: Some(Tone::Accent),
                ..
            }
        ));
        // With nothing left to hear, the trouble stays.
        view.route = Route::Transcript;
        view.session.error = Some("Meeting audio: it stopped".into());
        view.session
            .audio_source_retries
            .push(retry(MeetingAudioSource::SystemAudio));
        view.put_stopped_audio_aside(view.audio_retry_revision);
        assert!(matches!(
            line(&view),
            StripLine::Problem { closes: None, .. }
        ));
        // The same holds after cloud transcription was stopped for good.
        view.session.audio_source_retries.clear();
        view.session.error = None;
        view.session.cloud_speech_revoked = true;
        assert!(matches!(line(&view), StripLine::Note(_)));
        view.route = Route::Answer;
        assert!(matches!(line(&view), StripLine::Answer { .. }));
    }

    #[test]
    fn stop_stays_in_reach_when_the_meeting_is_paused_while_an_answer_is_written() {
        let mut view = strip(SessionSnapshot {
            status: SessionStatus::Paused,
            diagnostics_session_id: Some(uuid::Uuid::new_v4().to_string()),
            ..Default::default()
        });
        assert!(view.strip_stop().is_none());
        view.session.answer_controls.stop = Some([1; 16]);
        assert_eq!(view.strip_stop(), Some([1; 16]));
        assert!(matches!(
            view.strip_line(MeetingLanguage::English),
            StripLine::Writing(_)
        ));
    }

    #[test]
    fn a_failed_source_carries_its_fix() {
        let id = uuid::Uuid::new_v4().to_string();
        let mut view = strip(SessionSnapshot {
            diagnostics_session_id: Some(id.clone()),
            audio_source_retries: vec![AudioSourceRetry {
                source: MeetingAudioSource::Microphone,
                session_id: id,
            }],
            ..running()
        });
        assert!(matches!(
            view.strip_line(MeetingLanguage::English),
            StripLine::Problem {
                fix: Some(Fix::RetryStopped),
                ..
            }
        ));
        // A meeting that only transcribes has no answer to show.
        view.session.audio_source_retries.clear();
        view.session.transcription_only = true;
        view.session.answer = "Not for this meeting".into();
        assert!(!matches!(
            view.strip_line(MeetingLanguage::English),
            StripLine::Answer { .. }
        ));
    }

    #[test]
    fn a_failed_answer_is_told_while_a_side_of_the_call_is_stopped() {
        let id = uuid::Uuid::new_v4().to_string();
        let interrupted = "The connection broke off before the answer was finished.";
        let mut view = strip(SessionSnapshot {
            diagnostics_session_id: Some(id.clone()),
            audio_source_retries: vec![AudioSourceRetry {
                source: MeetingAudioSource::Microphone,
                session_id: id,
            }],
            error: Some("Local microphone: no input device".into()),
            generation_status: interrupted.into(),
            ..running()
        });
        let line = |view: &PanelView| view.strip_line(MeetingLanguage::English);
        match line(&view) {
            StripLine::Problem {
                text,
                closes: Some(MeetingUiAction::DismissError(_)),
                ..
            } => assert!(text.starts_with("The answer didn't arrive."), "{text}"),
            other => panic!("{other:?}"),
        }
        // Once that is put away, the stopped side has the line again.
        view.meeting_ui.dismissed_error = crate::view::ShownError::of(&view.session);
        assert!(matches!(
            line(&view),
            StripLine::Problem {
                fix: Some(Fix::RetryStopped),
                ..
            }
        ));
    }

    #[test]
    fn an_answer_has_the_line_only_for_a_while() {
        let said = |second| TranscriptLine {
            source: "Others".into(),
            text: format!("Words of second {second}."),
            scene: None,
            timing: None,
        };
        let mut session = SessionSnapshot {
            elapsed_seconds: 10,
            diagnostics_session_id: Some(uuid::Uuid::new_v4().to_string()),
            transcript: vec![said(9)],
            ..running()
        };
        let mut view = strip(session.clone());
        view.meeting_ui.line = StripLineOwner::Words;
        let line = |view: &PanelView| view.strip_line(MeetingLanguage::English);
        let mut goes = |view: &mut PanelView, second, change: &dyn Fn(&mut SessionSnapshot)| {
            session.elapsed_seconds = second;
            session.transcript.push(said(second));
            change(&mut session);
            view.update_session(true, session.clone());
            line(view)
        };
        // Nobody asked for this one, so the conversation keeps the line.
        let shown = goes(&mut view, 11, &|session| {
            session.answer = "An automatic answer.".into();
            session.answer_controls.displayed = Some([1; 16]);
            session.answer_controls.stop = Some([1; 16]);
            session.answer_controls.automatic = true;
        });
        assert!(matches!(shown, StripLine::Speech { .. }));
        assert!(view.meeting_ui.unseen_answer);
        // This one was asked for.
        let shown = goes(&mut view, 20, &|session| {
            session.answer = "The answer somebody wanted.".into();
            session.answer_controls.displayed = Some([2; 16]);
            session.answer_controls.stop = Some([2; 16]);
            session.answer_controls.automatic = false;
        });
        assert!(matches!(
            shown,
            StripLine::Answer {
                written: Written::Now,
                ..
            }
        ));
        let shown = goes(&mut view, 24, &|session| {
            session.answer_controls.stop = None
        });
        assert!(matches!(shown, StripLine::Answer { .. }));
        let shown = goes(&mut view, 31, &|_| {});
        assert!(matches!(shown, StripLine::Answer { .. }));
        // It was read by now, and the call goes on.
        let shown = goes(&mut view, 32, &|_| {});
        assert!(matches!(shown, StripLine::Speech { .. }));
        // Opened again, it stays until it is closed.
        view.select_route(Route::Answer);
        let shown = goes(&mut view, 90, &|_| {});
        assert!(matches!(shown, StripLine::Answer { .. }));
        view.select_route(Route::Transcript);
        assert!(matches!(line(&view), StripLine::Speech { .. }));
    }

    #[test]
    fn a_stopped_answer_says_so() {
        let mut view = strip(SessionSnapshot {
            answer: "The first half of a sentence".into(),
            generation_status: "Cancelled".into(),
            ..running()
        });
        view.session.answer_controls.displayed = Some([1; 16]);
        assert_eq!(
            view.strip_line(MeetingLanguage::English),
            StripLine::Answer {
                sentence: "The first half of a sentence".into(),
                written: Written::Stopped,
            }
        );
    }
}
