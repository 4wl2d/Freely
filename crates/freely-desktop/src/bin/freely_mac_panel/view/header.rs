//! The expanded panel's single header row. The left region carries Freely's
//! mark and the state of the current surface: in a meeting its state in words
//! and the clock, before one the name. It is the measured drag title, so it
//! never holds a control, and its trailing padding keeps a blank gap before
//! the first window tool. Quiet tools sit on the right, always in one order.
use super::audio::{meeting_status, source_activity};
use super::components::{privacy_width, small_button_width, PrivacyWords};
use super::meeting::text_width;
use super::notices::Notice;
use super::PanelView;
use crate::appearance::{scaled_length, theme, HEADER_HEIGHT, PANEL_INSET};
use crate::native::meeting_accessibility::{
    Frame as AccessibilityFrame, MeetingPanelControl, Target,
};
use crate::preparation::Preparation;
use crate::settings_window::SettingsSection;
use crate::view::text;
use crate::Message;
use freely_desktop::icons::{icon_sized, Icon};
use freely_desktop::kit::{self, Pulse, Role, Size};
use freely_desktop::onboarding::Step;
use freely_desktop::theme::{space, text as type_scale, Theme, Tone};
use freely_mac_host::protocol::{
    AudioSourceActivity, MeetingAudioSource, MeetingLanguage, SessionStatus,
};
use gpui::{
    div, prelude::*, px, rems, rgb, Context, Div, Font, FontFeatures, FontStyle, FontWeight,
    Pixels, SharedString, Stateful,
};
use std::sync::Arc;

/// What the header says about the current surface.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum HeaderState {
    /// Freely's name, before a meeting.
    Brand,
    /// Freely's name and the open editor, which has no title of its own.
    Caption(String),
    Meeting(MeetingState),
}

/// A meeting's state in words. Only a problem colours them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct MeetingState {
    pub(super) label: &'static str,
    /// Fewer words, for a panel that has no room for all of them. The icon
    /// in front says that something is wrong, and VoiceOver and the strip's
    /// tooltip keep the full words.
    pub(super) short: &'static str,
    pub(super) tone: Tone,
    /// Whether Freely hears the meeting now.
    pub(super) live: bool,
}

impl MeetingState {
    pub(super) fn words(&self, short: bool) -> &'static str {
        if short {
            self.short
        } else {
            self.label
        }
    }

    /// The mark in front: its bars stand while Freely listens and lie down
    /// while it does not. A problem has its icon there.
    pub(super) fn pulse(&self) -> Option<Pulse> {
        match self.tone {
            Tone::Warning | Tone::Danger => None,
            _ if self.live => Some(Pulse::Alive),
            _ => Some(Pulse::Still),
        }
    }
}

/// How much of the header fits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HeaderFit {
    /// Everything has its room. Otherwise the state ends in an ellipsis.
    whole: bool,
    mark: bool,
    /// The state in its short words.
    short: bool,
    /// "Freely" beside an open editor's name.
    brand: bool,
    privacy: PrivacyWords,
    unlock: UnlockWords,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UnlockWords {
    Full,
    Short,
    Icon,
}

/// What the header has to show, measured in words.
struct HeaderParts<'a> {
    state: &'a HeaderState,
    timer: Option<&'a str>,
    /// The privacy toggle and whether privacy is on.
    privacy: Option<bool>,
    unlock: bool,
    /// Icon-only tools at the right.
    tools: usize,
    language: MeetingLanguage,
}

const TOOL_GAP: f32 = space::XS;
/// Blank room between the state and the first tool. It stays part of the
/// drag region.
const TITLE_GAP: f32 = space::M;

/// Semibold words in the heading size, which `text_width` measures as
/// medium body text.
pub(super) fn heading_width(label: &str, rem: f32) -> f32 {
    text_width(label, rem) * (0.9375 / 0.875) * 1.03
}

/// The mark: five bars with four gaps.
pub(super) const MARK: f32 = 5.0 * 0.15625 + 4.0 * 0.125;

/// Fits the header into `content` points at `rem` points per em. The privacy
/// words give way first, then the words on Unlock, then the mark, and a long
/// state says less at the very end. What a person needs in a call, the state
/// and the clock, is never dropped.
fn fit_header(content: f32, rem: f32, parts: &HeaderParts) -> HeaderFit {
    let icon = 1.625 * rem;
    let alert = |tone: Tone| match tone {
        Tone::Warning | Tone::Danger => rem + space::S,
        _ => 0.0,
    };
    let title = |mark: bool, brand: bool, short: bool| {
        let words = match parts.state {
            HeaderState::Brand => heading_width("Freely", rem),
            HeaderState::Caption(caption) => {
                text_width(caption, rem)
                    + if brand {
                        heading_width("Freely", rem) + space::M
                    } else {
                        0.0
                    }
            }
            HeaderState::Meeting(state) => {
                alert(state.tone) + heading_width(state.words(short), rem)
            }
        };
        let marked = match parts.state {
            HeaderState::Meeting(state) => state.pulse().is_some(),
            _ => true,
        };
        let mark = if mark && marked {
            MARK * rem + space::M
        } else {
            0.0
        };
        let timer = parts
            .timer
            .map_or(0.0, |timer| space::M + heading_width(timer, rem));
        mark + words + timer + TITLE_GAP
    };
    let tools = |privacy: PrivacyWords, unlock: UnlockWords| {
        let mut widths = vec![icon; parts.tools];
        if let Some(on) = parts.privacy {
            widths.push(privacy_width(on, privacy, parts.language, rem));
        }
        if parts.unlock {
            let (full, short) = unlock_words(parts.language);
            widths.push(match unlock {
                UnlockWords::Full => small_button_width(full, true, rem),
                UnlockWords::Short => small_button_width(short, true, rem),
                UnlockWords::Icon => icon,
            });
        }
        let gaps = widths.len().saturating_sub(1) as f32 * TOOL_GAP;
        widths.iter().sum::<f32>() + gaps
    };
    let layouts = [
        (true, true, false, PrivacyWords::Full, UnlockWords::Full),
        (true, false, false, PrivacyWords::Full, UnlockWords::Full),
        (true, false, false, PrivacyWords::Short, UnlockWords::Full),
        (true, false, false, PrivacyWords::Icon, UnlockWords::Full),
        (true, false, false, PrivacyWords::Icon, UnlockWords::Short),
        (true, false, false, PrivacyWords::Icon, UnlockWords::Icon),
        (false, false, false, PrivacyWords::Icon, UnlockWords::Icon),
        (false, false, true, PrivacyWords::Icon, UnlockWords::Icon),
    ];
    let fits = layouts
        .into_iter()
        .find(|(mark, brand, short, privacy, unlock)| {
            title(*mark, *brand, *short) + tools(*privacy, *unlock) <= content
        });
    let (mark, brand, short, privacy, unlock) = fits.unwrap_or(layouts[layouts.len() - 1]);
    let needed = title(mark, brand, short) + tools(privacy, unlock);
    HeaderFit {
        // The blank room gives way before a word does.
        whole: needed - TITLE_GAP <= content,
        mark,
        short,
        brand,
        privacy,
        unlock,
    }
}

fn unlock_words(language: MeetingLanguage) -> (&'static str, &'static str) {
    (
        text(language, "Unlock position", "Разблокировать положение"),
        text(language, "Unlock", "Разблокировать"),
    )
}

/// Elapsed meeting time with tabular figures in mind: mm:ss for the first
/// hour, then h:mm:ss.
pub(super) fn header_timer(seconds: u64) -> String {
    let hours = seconds / 3600;
    let minutes = seconds / 60 % 60;
    let seconds = seconds % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes:02}:{seconds:02}")
    }
}

/// The system font with tabular figures, so a running timer never jitters.
pub(super) fn tabular_figures() -> Font {
    Font {
        family: ".SystemUIFont".into(),
        features: FontFeatures(Arc::new(vec![("tnum".into(), 1)])),
        fallbacks: None,
        weight: FontWeight::NORMAL,
        style: FontStyle::Normal,
    }
}

/// The meeting's state in words, for the header and the compact strip. A
/// problem colours its word and adds an icon; everything else is ink.
pub(super) fn state_words(theme: Theme, label: impl Into<SharedString>, tone: Tone) -> Div {
    let p = theme.palette;
    let glyph = match tone {
        Tone::Danger => Some(Icon::Error),
        Tone::Warning => Some(Icon::Warning),
        _ => None,
    };
    let color = if glyph.is_some() { p.tone(tone) } else { p.ink };
    div()
        .flex()
        .min_w_0()
        .items_center()
        .gap(px(space::S))
        .children(glyph.map(|glyph| icon_sized(glyph, rems(1.)).text_color(rgb(color))))
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_size(type_scale::heading())
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(color))
                .child(label.into()),
        )
}

/// The meeting clock. Tabular figures keep the row still every second.
pub(super) fn clock(theme: Theme, timer: String) -> Div {
    div()
        .relative()
        .flex_none()
        .text_size(type_scale::heading())
        .font(tabular_figures())
        .text_color(rgb(theme.palette.muted))
        .child(timer)
}

impl PanelView {
    pub(super) fn onboarding_step(&self) -> Option<Step> {
        self.preparation
            .as_ref()
            .filter(|_| !self.session_running)
            .and_then(|prep| prep.page.step())
    }

    /// Freely is capturing and transcribing: not paused, ending or waiting
    /// for its first audio.
    pub(super) fn listening(&self) -> bool {
        self.session_running
            && self.session.status == SessionStatus::Running
            && self.session.capture_ready
            && !self.session.cloud_speech_revoked
    }

    pub(super) fn open_editor(&self, language: MeetingLanguage) -> Option<&'static str> {
        let tr = |english, russian| text(language, english, russian);
        if self.chatgpt_settings.open {
            Some(tr("ChatGPT plan", "План ChatGPT"))
        } else if self.grok_build_settings.open {
            Some("Grok Build")
        } else if self.cloud_speech.open {
            Some(tr("Cloud transcription", "Облачная расшифровка"))
        } else if self.meeting_context.notes_open() {
            // Settings holds the instructions and profiles.
            Some(tr("Meeting notes", "Заметки встречи"))
        } else if self.custom_answers.open {
            Some(tr("Custom server", "Свой сервер"))
        } else if self.api_answers.as_ref().is_some_and(|pane| pane.open) {
            Some(tr("API answer models", "Модели ответов через API"))
        } else if self.local_answers.as_ref().is_some_and(|pane| pane.open) {
            Some(tr("Local answer models", "Локальные модели ответов"))
        } else {
            None
        }
    }

    /// A connection editor covers the page. Its headline says what it is, so
    /// the header keeps only the app's name.
    pub(crate) fn connection_editor_open(&self) -> bool {
        self.chatgpt_settings.open
            || self.grok_build_settings.open
            || self.cloud_speech.open
            || self.custom_answers.open
            || self.api_answers.as_ref().is_some_and(|pane| pane.open)
            || self.local_answers.as_ref().is_some_and(|pane| pane.open)
    }

    /// Before the first setup is done nothing is shared yet, and "Privacy
    /// off" would read as a warning beside the promise that audio stays on
    /// this Mac. The menu bar item can still turn it on, and then it shows.
    fn header_offers_privacy(&self) -> bool {
        self.preparation.as_ref().is_some_and(|prep| {
            self.session_running
                || prep.is_preparing()
                || (self.onboarding_step().is_some()
                    && (prep.choices.onboarding_completed || self.capture_privacy))
        })
    }

    /// Prepare keeps Settings in the header, also while the Settings window
    /// is open and holds its choices: the tool then brings that window
    /// forward, so the way back never disappears.
    fn header_offers_settings(&self) -> bool {
        self.preparation
            .as_ref()
            .is_some_and(Preparation::is_preparing)
            && (self.can_open_settings() || self.settings_hold_setup() || self.preparing_notes())
    }

    /// Prepare shows its notes page. Settings and Actions wait for it in
    /// their places, so the header looks the same on all four pages.
    pub(super) fn preparing_notes(&self) -> bool {
        !self.session_running
            && self.meeting_context.notes_open()
            && self
                .preparation
                .as_ref()
                .is_some_and(Preparation::is_preparing)
    }

    /// The VoiceOver value of the header status when no message is showing.
    pub(super) fn header_status(&self, language: MeetingLanguage) -> String {
        if let Some(editor) = self.open_editor(language) {
            editor.into()
        } else if let Some(update) = self.probe_tick {
            format!("Passive update {update}/100")
        } else if let Some(step) = self.onboarding_step() {
            // The same numbering as the guide's five steps, Welcome first,
            // and as the Windows guide.
            step.position(language == MeetingLanguage::Russian)
        } else if self.waiting_for_anyone() {
            text(language, "Waiting for audio", "Ждём звук").into()
        } else if matches!(self.header_state(language), HeaderState::Brand) {
            // Prepare draws no state, so VoiceOver hears what the page is for,
            // or, as the page's chip says, that Settings holds its choices.
            if self.settings_hold_setup() {
                text(language, "Settings is open", "Открыты настройки").into()
            } else {
                text(language, "Ready to start", "Готово к началу").into()
            }
        } else if self.session_running
            && !self.session.cloud_speech_revoked
            && (self.session.system_paused || !self.failed_sources().is_empty())
        {
            // The words name what stopped; the sentence would say Listening.
            self.meeting_state(language).label.into()
        } else if self.meeting_broke_off() {
            self.meeting_state(language).label.into()
        } else {
            meeting_status(&self.session, language)
        }
    }

    /// The state of the meeting in the words of the status vocabulary. A
    /// withdrawn permission gets a short phrase here and its full sentence in
    /// a notice and VoiceOver. A side that stopped needs a press, so it
    /// outranks the reconnecting and listening words.
    pub(super) fn meeting_state(&self, language: MeetingLanguage) -> MeetingState {
        let failed = if self.session_running {
            self.failed_sources()
        } else {
            Vec::new()
        };
        self.state_without(&failed, language)
    }

    /// Nobody is heard: every side of this meeting stopped.
    pub(super) fn nothing_is_heard(&self) -> bool {
        let failed = self.failed_sources();
        !failed.is_empty()
            && [
                MeetingAudioSource::Microphone,
                MeetingAudioSource::SystemAudio,
            ]
            .into_iter()
            .filter(|source| source_activity(&self.session, *source) != AudioSourceActivity::Off)
            .all(|source| failed.contains(&source))
    }

    /// The state of a meeting that goes on without the `failed` sides.
    fn state_without(
        &self,
        failed: &[MeetingAudioSource],
        language: MeetingLanguage,
    ) -> MeetingState {
        let tr = |(en, ru): (&'static str, &'static str)| text(language, en, ru);
        let session = &self.session;
        let state = |label, tone, live| MeetingState {
            label: tr(label),
            short: tr(label),
            tone,
            live,
        };
        let short = |state: MeetingState, short| MeetingState {
            short: tr(short),
            ..state
        };
        let running = matches!(
            session.status,
            SessionStatus::Running | SessionStatus::Recovering
        );
        if session.cloud_speech_revoked && (running || session.status == SessionStatus::Paused) {
            // Stopping it is the person's own choice, so it is a warning
            // rather than a failure.
            return short(
                state(
                    ("Cloud audio stopped", "Отправка звука остановлена"),
                    Tone::Warning,
                    false,
                ),
                ("No audio", "Нет звука"),
            );
        }
        if running && !failed.is_empty() {
            let title = if self.nothing_is_heard() {
                ("Audio stopped", "Звук остановлен")
            } else {
                super::stopped::stopped_title(failed)
            };
            // With one side left the meeting still listens.
            let live = session.status == SessionStatus::Running && !self.nothing_is_heard();
            return short(
                state(title, Tone::Warning, live),
                match failed {
                    _ if self.nothing_is_heard() => ("No audio", "Нет звука"),
                    [MeetingAudioSource::Microphone, ..] => ("Microphone", "Микрофон"),
                    _ => ("Meeting audio", "Звук встречи"),
                },
            );
        }
        let waiting = || {
            short(
                state(("Waiting for audio", "Ждём звук"), Tone::Neutral, false),
                ("Waiting…", "Ждём звук"),
            )
        };
        match &session.status {
            SessionStatus::Paused if session.system_paused => {
                state(("Auto-paused", "Автопауза"), Tone::Warning, false)
            }
            SessionStatus::Running if !session.capture_ready => waiting(),
            // Often nobody has spoken yet, so this is no alarm.
            SessionStatus::Running if self.waiting_for_anyone() => waiting(),
            SessionStatus::Running if session.transcription_only => short(
                state(
                    ("Transcription only", "Только расшифровка"),
                    Tone::Accent,
                    true,
                ),
                ("Transcribing", "Расшифровка"),
            ),
            SessionStatus::Running => state(("Listening", "Слушаю"), Tone::Accent, true),
            // A pause the person chose is not a problem.
            SessionStatus::Paused => state(("Paused", "Пауза"), Tone::Neutral, false),
            SessionStatus::Recovering => short(
                state(
                    ("Reconnecting audio…", "Восстанавливаем звук…"),
                    Tone::Warning,
                    false,
                ),
                ("Reconnecting…", "Соединяем…"),
            ),
            SessionStatus::Stopping => state(("Ending…", "Завершаем…"), Tone::Neutral, false),
            // A meeting that ran did start.
            SessionStatus::Failed if self.meeting_broke_off() => {
                state(("Stopped", "Прервана"), Tone::Danger, false)
            }
            SessionStatus::Failed => short(
                state(
                    ("Unable to start", "Не удалось запустить"),
                    Tone::Danger,
                    false,
                ),
                ("Not started", "Не начата"),
            ),
            SessionStatus::Preparing => short(
                state(
                    ("Starting audio…", "Подключаем звук…"),
                    Tone::Neutral,
                    false,
                ),
                ("Starting…", "Подключаем…"),
            ),
            SessionStatus::Unspecified | SessionStatus::Idle | SessionStatus::Stopped => {
                state(("Idle", "Ожидание"), Tone::Neutral, false)
            }
            SessionStatus::Unknown(_) => short(
                state(
                    ("Status unavailable", "Состояние недоступно"),
                    Tone::Warning,
                    false,
                ),
                ("Unknown", "Неизвестно"),
            ),
        }
    }

    /// The last meeting ran and ended without anybody ending it.
    fn meeting_broke_off(&self) -> bool {
        !self.session_running
            && self.session.status == SessionStatus::Failed
            && self
                .preparation
                .as_ref()
                .is_some_and(|prep| prep.meeting_ran)
    }

    /// The person has closed what Prepare said about the last start or
    /// meeting, and the page is ready for the next one.
    fn problem_put_away(&self) -> bool {
        let error = self.session.error.as_deref();
        self.preparation
            .as_ref()
            .zip(error)
            .is_some_and(|(prep, error)| prep.has_put_away(error))
    }

    pub(super) fn header_state(&self, language: MeetingLanguage) -> HeaderState {
        if self.connection_editor_open() || self.meeting_context.notes_open() {
            // The page's own headline names it.
            HeaderState::Brand
        } else if let Some(editor) = self.open_editor(language) {
            HeaderState::Caption(editor.into())
        } else if let Some(update) = self.probe_tick {
            HeaderState::Caption(format!("Passive update {update}/100"))
        } else if self.onboarding_step().is_some()
            || (!self.session_running
                && (self.problem_put_away()
                    || matches!(
                        self.session.status,
                        SessionStatus::Unspecified | SessionStatus::Idle | SessionStatus::Stopped
                    )))
        {
            // The guide names its step on the waterline.
            HeaderState::Brand
        } else {
            // The message about one stopped side says so itself while it is
            // open. The meeting goes on, and so do its words and its clock.
            let told = self.session_running
                && !self.compact_meeting
                && !self.nothing_is_heard()
                && !self.stopped_audio_put_aside();
            HeaderState::Meeting(if told {
                self.state_without(&[], language)
            } else {
                self.meeting_state(language)
            })
        }
    }

    /// `notice` is the most important panel message. When messages cannot
    /// show in the page flow, its title replaces the state as one line.
    pub(super) fn header(
        &self,
        language: MeetingLanguage,
        width: Pixels,
        notice: Option<&Notice>,
        inline_notice: bool,
        accessibility: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Div {
        let tr = |english, russian| text(language, english, russian);
        let theme = theme();
        let palette = theme.palette;
        let onboarding = self.onboarding_step().is_some();
        let unlock = self.position_locked && onboarding;
        let privacy = self.header_offers_privacy();
        let settings = self.header_offers_settings();
        let actions = self.header_has_actions();
        let state = self.header_state(language);
        let timer = self
            .session_running
            .then(|| header_timer(self.session.elapsed_seconds));
        let fit = |collapse: bool| {
            fit_header(
                f32::from(width) - 2.0 * PANEL_INSET,
                16.0 * self.text_scale(),
                &HeaderParts {
                    state: &state,
                    timer: timer.as_deref(),
                    privacy: privacy.then_some(self.capture_privacy),
                    unlock,
                    tools: 1 + [settings, actions, collapse]
                        .map(usize::from)
                        .iter()
                        .sum::<usize>(),
                    language,
                },
            )
        };
        // Where a long state needs the room at large text, Collapse is in
        // Actions alone.
        let collapse = self.session_running && !self.compact_meeting && fit(true).whole;
        let fit = fit(collapse);
        let pulse = match &state {
            HeaderState::Meeting(state) => state.pulse(),
            _ => Some(Pulse::Alive),
        };
        let mark = pulse
            .filter(|_| fit.mark)
            .map(|pulse| kit::mark(theme, pulse));
        // A message leads the status; during a meeting the meeting state
        // still follows it.
        let status_value = match notice {
            None => self.header_status(language),
            Some(notice) if self.session_running => {
                format!("{} · {}", notice.status, self.header_status(language))
            }
            Some(notice) => notice.status.clone(),
        };
        let brand = || {
            div()
                .flex_none()
                .text_size(type_scale::heading())
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(palette.ink))
                .child("Freely")
        };
        let words = match notice.filter(|_| inline_notice) {
            Some(notice) => notice.inline(theme),
            None => match state {
                HeaderState::Brand => brand(),
                HeaderState::Caption(caption) => div()
                    .flex()
                    .min_w_0()
                    .items_center()
                    .gap(px(space::M))
                    .when(fit.brand, |row| row.child(brand()))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(type_scale::body())
                            .text_color(rgb(palette.muted))
                            .child(caption),
                    ),
                HeaderState::Meeting(state) => {
                    state_words(theme, state.words(fit.short), state.tone)
                }
            },
        };
        let state = div()
            .flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .items_center()
            .gap(px(space::M))
            .relative()
            .when_some(accessibility, |row, frame| {
                row.child(frame.marker(
                    Target::Status,
                    tr("Meeting status", "Статус встречи").into(),
                    Some(status_value),
                ))
            })
            .child(words)
            .children(timer.map(|timer| {
                clock(theme, timer.clone()).when_some(accessibility, |clock, frame| {
                    clock.child(frame.marker(
                        Target::MeetingTimer,
                        tr("Elapsed time", "Время встречи").into(),
                        Some(timer),
                    ))
                })
            }));
        // Everything up to the first control belongs to the drag region.
        let title = div()
            .flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .items_center()
            .gap(px(space::M))
            .pr(px(TITLE_GAP))
            .children(mark)
            .child(state)
            .when(self.can_drag(), |title| self.drag_header.mark(title));

        // The tools keep their places: one that is blocked for a moment is
        // drawn disabled with the reason, so Hide never moves.
        let blocked = |available: bool| {
            (!available).then(|| {
                let (en, ru) = self.header_tool_blocker();
                tr(en, ru)
            })
        };
        let controls = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(TOOL_GAP))
            .when(privacy, |row| {
                row.child(self.privacy_pill(accessibility, fit.privacy, cx))
            })
            .when(settings, |row| {
                let blocked = blocked(!self.preparing_notes());
                row.child(self.settings_tool(language, blocked, accessibility, cx))
            })
            .when(actions, |row| {
                row.child(self.header_tool_with(
                    "open-actions",
                    Icon::Command,
                    tr("Actions", "Действия"),
                    Some("⌘K"),
                    blocked(self.can_show_actions()),
                    MeetingPanelControl::Actions,
                    accessibility,
                    cx,
                ))
            })
            .when(collapse, |row| {
                row.child(self.header_tool_with(
                    "collapse-meeting",
                    Icon::Collapse,
                    tr("Collapse", "Свернуть"),
                    None,
                    blocked(self.can_collapse_meeting()),
                    MeetingPanelControl::Collapse,
                    accessibility,
                    cx,
                ))
            })
            .when(unlock, |row| {
                row.child(self.unlock_button(language, fit.unlock, accessibility, cx))
            })
            .child(self.header_tool(
                "hide",
                Icon::Hide,
                tr("Hide", "Скрыть"),
                MeetingPanelControl::Hide,
                accessibility,
                cx,
            ));
        div()
            .flex()
            .flex_none()
            .items_center()
            .h(scaled_length(HEADER_HEIGHT))
            .child(title)
            .child(controls)
    }

    /// An icon-only window tool. Its tooltip and accessible name use the
    /// same full words.
    fn header_tool(
        &self,
        id: &'static str,
        glyph: Icon,
        label: &'static str,
        control: MeetingPanelControl,
        accessibility: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        self.header_tool_with(id, glyph, label, None, None, control, accessibility, cx)
    }

    /// Why Settings, Actions or Collapse cannot be used for a moment.
    fn header_tool_blocker(&self) -> (&'static str, &'static str) {
        if self.end_confirmation.is_some() {
            (
                "Keep the meeting running first",
                "Сначала вернитесь к встрече",
            )
        } else if self.settings_hold_setup() {
            ("Close Settings first", "Сначала закройте настройки")
        } else if self.preparing_notes() {
            ("Close the notes first", "Сначала закройте заметки")
        } else {
            self.transport_blocker()
        }
    }

    /// A header tool with an optional shortcut in its tooltip. A tool with
    /// a `blocked` reason stays in place, disabled, and says why.
    #[allow(clippy::too_many_arguments)]
    fn header_tool_with(
        &self,
        id: &'static str,
        glyph: Icon,
        label: &'static str,
        keys: Option<&'static str>,
        blocked: Option<&'static str>,
        control: MeetingPanelControl,
        accessibility: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let theme = theme();
        let tip = match (blocked, keys) {
            (Some(reason), _) => format!("{label}\n{reason}"),
            (None, Some(keys)) => format!("{label} · {keys}"),
            (None, None) => label.to_owned(),
        };
        let button = kit::icon_button(id, glyph)
            .size(Size::Small)
            .disabled(blocked.is_some())
            .build(theme)
            .tooltip(kit::tooltip(theme, tip));
        match blocked {
            None => button
                .on_click(cx.listener(move |view, _, _, _| {
                    let _ = view.send.send(control.message());
                }))
                .relative()
                .when_some(accessibility, |button, frame| {
                    button.child(frame.meeting_panel_marker(label, control, None))
                }),
            Some(reason) => {
                let target = match control {
                    MeetingPanelControl::Actions => Target::OpenActions,
                    _ => Target::MeetingCollapse,
                };
                button.relative().when_some(accessibility, |button, frame| {
                    button.child(frame.marker(target, label.into(), Some(reason.into())))
                })
            }
        }
    }

    fn settings_tool(
        &self,
        language: MeetingLanguage,
        blocked: Option<&'static str>,
        accessibility: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let theme = theme();
        let label = text(language, "Settings", "Настройки");
        let button = kit::icon_button("hint-shortcut-settings", Icon::Settings)
            .size(Size::Small)
            .disabled(blocked.is_some())
            .build(theme);
        if let Some(reason) = blocked {
            return button
                .tooltip(kit::tooltip(theme, format!("{label}\n{reason}")))
                .relative()
                .when_some(accessibility, |button, frame| {
                    button.child(frame.marker(
                        Target::OpenAppearance,
                        label.into(),
                        Some(reason.into()),
                    ))
                });
        }
        button
            .tooltip(kit::tooltip(theme, format!("{label} ⌘,")))
            .on_click(cx.listener(|view, _, _, _| {
                let _ = view
                    .send
                    .send(Message::OpenSettingsSection(SettingsSection::Interface));
            }))
            .relative()
            .when_some(accessibility, |button, frame| {
                button.child(frame.appearance_marker(label))
            })
    }

    fn unlock_button(
        &self,
        language: MeetingLanguage,
        words: UnlockWords,
        accessibility: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let theme = theme();
        let (label, short) = unlock_words(language);
        let button = match words {
            UnlockWords::Full => kit::button("unlock-position", label).icon(Icon::Unlock),
            UnlockWords::Short => kit::button("unlock-position", short).icon(Icon::Unlock),
            UnlockWords::Icon => kit::icon_button("unlock-position", Icon::Unlock),
        };
        let control = MeetingPanelControl::UnlockPosition;
        button
            .role(Role::Quiet)
            .size(Size::Small)
            .build(theme)
            .tooltip(kit::tooltip(theme, label))
            .on_click(cx.listener(move |view, _, _, _| {
                let _ = view.send.send(control.message());
            }))
            .relative()
            .when_some(accessibility, |button, frame| {
                button.child(frame.meeting_panel_marker(label, control, None))
            })
    }

    /// The top strip of the expanded panel and the compact strip. While the
    /// panel can move it shows a grip; while its position is locked it shows
    /// a lock at the same centre. Native code owns the drag itself.
    pub(super) fn drag_grip(&self, height: f32) -> Div {
        let theme = theme();
        let palette = theme.palette;
        let language = self.settings_language();
        let strip = div()
            .flex_none()
            .flex()
            .h(px(height))
            .items_center()
            .justify_center();
        if self.can_drag() {
            let tip: SharedString = text(
                language,
                "Drag to move · hold Option for free placement",
                "Перетащите, чтобы переместить · с Option — свободно",
            )
            .into();
            strip.cursor(gpui::CursorStyle::OpenHand).child(
                div()
                    .id("drag-grip")
                    .flex()
                    .items_center()
                    .justify_center()
                    .w(px(64.0))
                    .h_full()
                    // The native drag consumes the mouse, so drop the tooltip
                    // while moving instead of leaving it on the panel.
                    .when(!self.dragging, |zone| {
                        zone.tooltip(kit::tooltip(theme, tip))
                    })
                    .child(
                        div()
                            .w(px(38.0))
                            .h(px(3.0))
                            .rounded_full()
                            .bg(rgb(palette.muted)),
                    ),
            )
        } else if self.position_locked && self.actions.is_none() {
            let size = (height - 4.0).clamp(8.0, 12.0);
            strip.child(
                div()
                    .id("position-lock")
                    .flex()
                    .items_center()
                    .justify_center()
                    .w(px(32.0))
                    .h_full()
                    .tooltip(kit::tooltip(
                        theme,
                        text(language, "Position locked", "Положение заблокировано"),
                    ))
                    .child(
                        icon_sized(Icon::Lock, rems(0.75))
                            .size(px(size))
                            .text_color(rgb(palette.muted)),
                    ),
            )
        } else {
            strip
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::tests::active_panel;
    use freely_mac_host::protocol::{AudioSourceActivity, SessionSnapshot};

    #[test]
    fn the_timer_switches_to_hours_after_the_first_hour() {
        assert_eq!(header_timer(0), "00:00");
        assert_eq!(header_timer(754), "12:34");
        assert_eq!(header_timer(3599), "59:59");
        assert_eq!(header_timer(3600), "1:00:00");
        assert_eq!(header_timer(3600 * 12 + 61), "12:01:01");
    }

    /// The header's fit for a meeting, a page or the guide.
    fn fitted(width: f32, scale: f32, parts: HeaderParts) -> HeaderFit {
        fit_header(width - 2.0 * PANEL_INSET, 16.0 * scale, &parts)
    }

    fn meeting(state: &HeaderState, language: MeetingLanguage) -> HeaderParts<'_> {
        HeaderParts {
            state,
            timer: Some("1:12:34"),
            privacy: Some(true),
            unlock: false,
            // Actions, Collapse and Hide.
            tools: 3,
            language,
        }
    }

    #[test]
    fn a_meeting_keeps_its_state_and_every_tool_at_each_size() {
        for (language, label) in [
            (MeetingLanguage::English, "Listening"),
            (MeetingLanguage::Russian, "Слушаю"),
        ] {
            let state = HeaderState::Meeting(MeetingState {
                label,
                short: label,
                tone: Tone::Accent,
                live: true,
            });
            // The usual panel says everything.
            let usual = fitted(720., 1., meeting(&state, language));
            assert!(usual.mark);
            assert_eq!(usual.privacy, PrivacyWords::Full);
            // The words of the toggle give way before the mark.
            let small = fitted(520., 1., meeting(&state, language));
            assert!(small.mark);
            assert_ne!(small.privacy, PrivacyWords::Icon);
            // At the largest text in the smallest panel the state, the clock
            // and four icons are left.
            let least = fitted(520., 2., meeting(&state, language));
            assert_eq!(least.privacy, PrivacyWords::Icon);
            assert!(least.whole);
        }
    }

    #[test]
    fn the_state_has_one_mark_or_one_icon() {
        let state = |tone, live| MeetingState {
            label: "Auto-paused",
            short: "Auto-paused",
            tone,
            live,
        };
        assert!(state(Tone::Accent, true).pulse() == Some(Pulse::Alive));
        assert!(state(Tone::Neutral, false).pulse() == Some(Pulse::Still));
        // With one voice left the icon still stands alone.
        for live in [false, true] {
            assert!(state(Tone::Warning, live).pulse().is_none());
            assert!(state(Tone::Danger, live).pulse().is_none());
        }
    }

    #[test]
    fn a_shorter_header_never_says_more() {
        let words = |fit: HeaderFit| {
            let privacy = match fit.privacy {
                PrivacyWords::Full => 2,
                PrivacyWords::Short => 1,
                PrivacyWords::Icon => 0,
            };
            let unlock = match fit.unlock {
                UnlockWords::Full => 2,
                UnlockWords::Short => 1,
                UnlockWords::Icon => 0,
            };
            (
                usize::from(fit.mark),
                unlock,
                privacy,
                usize::from(fit.brand),
            )
        };
        for language in [MeetingLanguage::English, MeetingLanguage::Russian] {
            for state in [
                HeaderState::Brand,
                HeaderState::Caption("Контекст и инструкции".into()),
            ] {
                let mut before = words(fitted(
                    900.,
                    1.,
                    HeaderParts {
                        state: &state,
                        timer: None,
                        privacy: Some(true),
                        unlock: true,
                        tools: 1,
                        language,
                    },
                ));
                for width in (300..900).rev().step_by(20) {
                    let now = words(fitted(
                        width as f32,
                        1.,
                        HeaderParts {
                            state: &state,
                            timer: None,
                            privacy: Some(true),
                            unlock: true,
                            tools: 1,
                            language,
                        },
                    ));
                    assert!(now <= before, "{language:?} {width}: {before:?} {now:?}");
                    before = now;
                }
            }
        }
    }

    #[test]
    fn the_state_words_follow_the_meeting_status_vocabulary() {
        let mut view = active_panel(SessionSnapshot {
            status: SessionStatus::Running,
            capture_ready: true,
            ..Default::default()
        });
        for language in [MeetingLanguage::English, MeetingLanguage::Russian] {
            for status in [
                SessionStatus::Running,
                SessionStatus::Paused,
                SessionStatus::Recovering,
                SessionStatus::Stopping,
                SessionStatus::Failed,
                SessionStatus::Preparing,
                SessionStatus::Idle,
                SessionStatus::Unknown("later".into()),
            ] {
                view.session.status = status;
                let state = view.meeting_state(language);
                assert_eq!(state.label, meeting_status(&view.session, language));
            }
        }
        view.session.status = SessionStatus::Running;
        let said = |view: &PanelView, language| {
            let state = view.meeting_state(language);
            (state.label, state.tone, state.live)
        };
        assert_eq!(
            said(&view, MeetingLanguage::English),
            ("Listening", Tone::Accent, true)
        );
        assert!(view.listening());
        view.session.capture_ready = false;
        assert_eq!(said(&view, MeetingLanguage::English).0, "Waiting for audio");
        assert!(!view.listening());
        view.session.capture_ready = true;
        view.session.cloud_speech_revoked = true;
        assert_eq!(
            said(&view, MeetingLanguage::English),
            ("Cloud audio stopped", Tone::Warning, false)
        );
        assert_eq!(
            said(&view, MeetingLanguage::Russian).0,
            "Отправка звука остановлена"
        );
        assert!(!view.listening());
        assert!(view
            .header_status(MeetingLanguage::English)
            .starts_with("Cloud audio stopped."));
    }

    #[test]
    fn one_stopped_side_leaves_the_state_to_its_message() {
        let id = uuid::Uuid::new_v4().to_string();
        let retry = |source| freely_mac_host::protocol::AudioSourceRetry {
            source,
            session_id: id.clone(),
        };
        let mut view = active_panel(SessionSnapshot {
            status: SessionStatus::Running,
            capture_ready: true,
            diagnostics_session_id: Some(id.clone()),
            microphone_activity: AudioSourceActivity::Unavailable,
            system_audio_activity: AudioSourceActivity::Low,
            audio_source_retries: vec![retry(MeetingAudioSource::Microphone)],
            ..Default::default()
        });
        let shown = |view: &PanelView| match view.header_state(MeetingLanguage::English) {
            HeaderState::Meeting(state) => (state.label, state.short, state.tone),
            other => panic!("{other:?}"),
        };
        assert_eq!(shown(&view), ("Listening", "Listening", Tone::Accent));
        // VoiceOver, the strip and a person who closed the message still
        // learn what stopped.
        assert_eq!(
            view.header_status(MeetingLanguage::English),
            "Microphone stopped"
        );
        view.put_stopped_audio_aside(view.audio_retry_revision);
        assert_eq!(
            shown(&view),
            ("Microphone stopped", "Microphone", Tone::Warning)
        );
        view.session
            .audio_source_retries
            .push(retry(MeetingAudioSource::SystemAudio));
        assert_eq!(shown(&view), ("Audio stopped", "No audio", Tone::Warning));
    }

    #[test]
    fn a_quiet_call_keeps_the_pinned_waiting_words() {
        use freely_mac_host::protocol::{TranscriptDetail, TranscriptLine, TranscriptTiming};
        let mut view = active_panel(SessionSnapshot {
            status: SessionStatus::Running,
            capture_ready: true,
            elapsed_seconds: 5,
            system_audio_activity: AudioSourceActivity::Quiet,
            ..Default::default()
        });
        assert!(view.waiting_for_call());
        let state = view.meeting_state(MeetingLanguage::English);
        assert_eq!(
            (state.label, state.tone, state.live),
            ("Waiting for audio", Tone::Neutral, false)
        );
        assert_eq!(
            view.header_status(MeetingLanguage::English),
            "Waiting for audio"
        );
        // Their own words are heard, so Freely is listening to somebody.
        let mut heard = view.session.clone();
        heard.transcript = vec![TranscriptLine {
            source: "Local microphone".into(),
            text: "Can you hear me?".into(),
            timing: Some(TranscriptTiming {
                source: MeetingAudioSource::Microphone,
                start_seconds: 1,
                detail: TranscriptDetail::Final,
            }),
            scene: None,
        }];
        view.update_session(true, heard);
        assert!(view.waiting_for_call());
        let state = view.meeting_state(MeetingLanguage::English);
        assert_eq!((state.label, state.live), ("Listening", true));
        assert_eq!(view.header_status(MeetingLanguage::English), "Listening");
    }

    #[test]
    fn prepare_keeps_the_way_back_to_settings_while_settings_is_open() {
        use crate::settings_window::SettingsScope;
        use crate::view::SettingsSurface;
        let mut view = active_panel(Default::default());
        view.session_running = false;
        view.preparation
            .as_mut()
            .unwrap()
            .change_page(crate::view::welcome::SetupPage::Preparation);
        assert!(view.header_offers_settings());
        assert!(view.can_show_actions());
        view.settings = Some(SettingsSurface::new(
            gpui::WindowId::from(1),
            SettingsScope::Preparation,
        ));
        // Settings cannot open twice and Actions waits for it to close,
        // but the header keeps Settings, which brings the window forward,
        // and Prepare draws Actions disabled with that reason.
        assert!(!view.can_open_settings());
        assert!(!view.can_show_actions());
        assert!(view.header_offers_settings());
        assert!(view.settings_hold_setup());
        // VoiceOver hears why.
        assert_eq!(
            view.header_status(MeetingLanguage::English),
            "Settings is open"
        );
        assert_eq!(
            view.header_status(MeetingLanguage::Russian),
            "Открыты настройки"
        );
        // A guide page and a running meeting never draw it.
        view.preparation
            .as_mut()
            .unwrap()
            .change_page(crate::view::welcome::SetupPage::Ready);
        assert!(!view.header_offers_settings());
        view.preparation
            .as_mut()
            .unwrap()
            .change_page(crate::view::welcome::SetupPage::Preparation);
        view.session_running = true;
        assert!(!view.header_offers_settings());
    }

    #[test]
    fn setup_says_the_step_to_voiceover_and_the_name_on_screen() {
        let mut view = active_panel(Default::default());
        view.session_running = false;
        view.preparation
            .as_mut()
            .unwrap()
            .choices
            .onboarding_completed = false;
        view.preparation
            .as_mut()
            .unwrap()
            .change_page(crate::view::welcome::SetupPage::Audio);
        // The header and the guide's step indicator number the same five
        // steps, Welcome first, as on Windows.
        assert_eq!(view.header_status(MeetingLanguage::English), "Step 2 / 5");
        assert_eq!(view.header_status(MeetingLanguage::Russian), "Шаг 2 / 5");
        assert_eq!(Step::Audio.progress(false), "Audio · Step 2 / 5");
        assert!(!view.header_offers_privacy(), "nothing is shared yet");
        view.capture_privacy = true;
        assert!(view.header_offers_privacy(), "it says what is on");
        // The page names its own step, so the header does not repeat it.
        assert_eq!(
            view.header_state(MeetingLanguage::English),
            HeaderState::Brand
        );
        view.preparation
            .as_mut()
            .unwrap()
            .change_page(crate::view::welcome::SetupPage::Welcome);
        assert_eq!(view.header_status(MeetingLanguage::English), "Step 1 / 5");
        assert_eq!(view.header_status(MeetingLanguage::Russian), "Шаг 1 / 5");
    }
}
