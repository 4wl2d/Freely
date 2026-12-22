//! Panel-level messages: a lock that could not be saved, Settings that did
//! not open, update results and saved settings that need a fresh read. They
//! sit in the page flow, never over its controls: on Prepare under the
//! header, in a meeting under the composer, which stays the first body row.
//! AppKit fields draw above GPUI, so while an editor with native fields is
//! open a message shrinks to one line in the header instead. VoiceOver reads
//! the most important one with the header status, and all of them as one
//! text element.
use super::components::Message as PageMessage;
use super::header::state_words;
use super::reading::transcript_text;
use super::{PanelView, UpdateNotice};
use crate::appearance::theme;
use crate::native::meeting_accessibility::{Choice, Frame as AccessibilityFrame, Target};
use crate::preparation::{self, Preparation};
use crate::view::text;
use crate::Message;
use freely_desktop::icons::Icon;
use freely_desktop::kit::{self, Role, Size};
use freely_desktop::page::joined;
use freely_desktop::theme::{space, Theme, Tone};
use freely_desktop::updates::{UpdateStatus, RELEASES_URL};
use freely_mac_host::protocol::{MeetingLanguage, SessionSnapshot, SessionStatus};
use gpui::{div, prelude::*, px, rems, Context, Div, Pixels, SharedString, Stateful};

/// An action offered by the panel chrome. GPUI clicks and VoiceOver send the
/// same value, and the runtime rechecks it against the current state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChromeAction {
    RetryPositionLock,
    DismissPositionError,
    OpenSettings,
    DismissSettingsError,
    OpenReleases,
    RetryUpdateCheck,
    DismissUpdate,
    ReloadSettings,
    DismissReload,
    RevealDiagnostics,
    CopyKeptWords,
    /// Put the kept transcript away. Freely asks first while it has the only
    /// copy.
    ForgetKeptWords,
    ForgetOnlyCopy,
}

/// The transcript of a meeting whose process went away before anybody could
/// save it. It lives only in this panel, until it is copied and a meeting
/// starts, or somebody puts it away.
pub(crate) struct KeptWords {
    text: String,
    /// Freely sends the panel only the newest part of a long transcript.
    whole: bool,
    copied: bool,
    /// Somebody wants to put the only copy away and has not confirmed it.
    asked: bool,
}

impl KeptWords {
    fn title(&self, language: MeetingLanguage) -> &'static str {
        if self.whole {
            text(
                language,
                "The transcript is still here",
                "Транскрипт ещё здесь",
            )
        } else {
            text(
                language,
                "The end of the transcript is still here",
                "Конец транскрипта ещё здесь",
            )
        }
    }
}

fn copied_words(language: MeetingLanguage) -> (&'static str, &'static str) {
    (
        text(language, "Transcript copied", "Транскрипт скопирован"),
        text(
            language,
            "Paste it where you want to keep it.",
            "Вставьте его туда, где хотите сохранить.",
        ),
    )
}

fn copy_kept_words(language: MeetingLanguage) -> (ChromeAction, &'static str, Icon) {
    let label = text(language, "Copy the transcript", "Скопировать транскрипт");
    (ChromeAction::CopyKeptWords, label, Icon::Copy)
}

impl ChromeAction {
    fn id(self) -> &'static str {
        match self {
            Self::RetryPositionLock => "retry-position-lock",
            Self::DismissPositionError => "dismiss-position-error",
            Self::OpenSettings => "retry-open-settings",
            Self::DismissSettingsError => "dismiss-settings-error",
            Self::OpenReleases => "open-update-releases",
            Self::RetryUpdateCheck => "retry-update-check",
            Self::DismissUpdate => "dismiss-update-notice",
            Self::ReloadSettings => "reload-settings",
            Self::DismissReload => "dismiss-reload-notice",
            Self::RevealDiagnostics => "show-diagnostics-report",
            Self::CopyKeptWords => "copy-kept-transcript",
            Self::ForgetKeptWords => "forget-kept-transcript",
            Self::ForgetOnlyCopy => "forget-only-transcript",
        }
    }
}

/// One header message.
pub(super) struct Notice {
    tone: Tone,
    title: SharedString,
    body: Option<&'static str>,
    /// The VoiceOver value of the header status while this message shows.
    pub(super) status: String,
    actions: Vec<(ChromeAction, &'static str, Icon)>,
    dismiss: Option<ChromeAction>,
}

impl Notice {
    /// Whether the message is about something to do. News is not.
    fn needs_the_person(&self) -> bool {
        !matches!(self.tone, Tone::Neutral | Tone::Success)
    }

    /// The message as one line in the header's state region.
    pub(super) fn inline(&self, theme: Theme) -> Div {
        state_words(theme, self.title.clone(), self.tone)
    }
}

/// How many messages wait behind the ones that show.
pub(super) fn waiting_words(count: usize, language: MeetingLanguage) -> String {
    match language {
        MeetingLanguage::Russian => format!("Ещё сообщений: {count}"),
        _ if count == 1 => "1 more message".into(),
        _ => format!("{count} more messages"),
    }
}

impl PanelView {
    /// AppKit draws these editors' fields above GPUI. A message would hide
    /// under them. The list follows native.rs: the cloud speech and custom
    /// server fields (shared provider rows), the local answer address, the
    /// API key field, and the instructions editor that the context preset,
    /// meeting notes and profile editors share. ChatGPT and Grok Build draw
    /// only GPUI controls; the meeting composer has its own spacing.
    fn native_fields_open(&self) -> bool {
        self.cloud_speech.open
            || self.custom_answers.open
            || self.meeting_context.is_open()
            || self.local_answers.as_ref().is_some_and(|local| local.open)
            || self.api_answers.as_ref().is_some_and(|api| api.open)
    }

    /// Whether messages show in the page flow. The Actions sheet and the
    /// compact strip show none, and neither does the End page: the messages
    /// wait there until the person comes back. Editors with native fields
    /// get the first one as a header line instead.
    pub(super) fn toasts_allowed(&self) -> bool {
        self.actions.is_none()
            && !self.compact_meeting
            && self.end_confirmation.is_none()
            && !self.native_fields_open()
    }

    pub(super) fn notice_in_header(&self) -> bool {
        self.actions.is_none()
            && !self.compact_meeting
            && self.end_confirmation.is_none()
            && self.native_fields_open()
    }

    fn visible_update(&self) -> Option<&UpdateNotice> {
        self.update_notice.as_ref().filter(|_| {
            // An editor's page keeps the header for the words that say where
            // the person is.
            !self.session_running
                && !self.connection_editor_open()
                && !self.meeting_context.is_open()
        })
    }

    /// Saved settings that only a fresh read from disk can reconcile. Hide
    /// and Show perform that read, and so does Refresh settings.
    pub(super) fn reload_required(&self) -> bool {
        self.look_needs_reload() || self.rows_that_need_reload() != [false; 3]
    }

    /// The same for the choices only Settings shows.
    fn look_needs_reload(&self) -> bool {
        use freely_mac_host::protocol::{HintShortcutError, PanelOpacityError, TextSizeError};
        self.hint_shortcut.error == Some(HintShortcutError::ReloadRequired)
            || self.panel_opacity.error == Some(PanelOpacityError::ReloadRequired)
            || self.text_size.error == Some(TextSizeError::ReloadRequired)
            || self.answer_language.needs_reload()
    }

    /// The same for what the setup pages have rows for: speech, AI answers
    /// and meeting notes.
    fn rows_that_need_reload(&self) -> [bool; 3] {
        let speech = self.cloud_speech.needs_reload()
            || self
                .preparation
                .as_ref()
                .is_some_and(Preparation::speech_needs_reload);
        let answers = self.custom_answers.needs_reload()
            || self.grok_build_settings.needs_reload()
            || self
                .local_answers
                .as_ref()
                .is_some_and(|local| local.requires_reload())
            || self
                .api_answers
                .as_ref()
                .is_some_and(|api| api.requires_reload());
        [speech, answers, self.meeting_context.requires_reload()]
    }

    /// The setup page on screen says it beside what it is about, with the
    /// same way out.
    fn page_tells_reload(&self) -> bool {
        !self.look_needs_reload()
            && self.can_open_setup_editor()
            && self.preparation.as_ref().is_some_and(|prep| {
                self.rows_that_need_reload()
                    .into_iter()
                    .zip(prep.rows_with_reload())
                    .all(|(needed, shown)| shown || !needed)
            })
    }

    /// The open connection editor says that its own save is uncertain, next
    /// to the connection it is about and with the same way out.
    fn editor_tells_reload(&self) -> bool {
        let speech = &self.cloud_speech;
        let grok = &self.grok_build_settings;
        (speech.open && speech.needs_reload())
            || (self.custom_answers.open && self.custom_answers.needs_reload())
            || (grok.open && grok.needs_reload())
            || self
                .local_answers
                .as_ref()
                .is_some_and(|local| local.open && local.requires_reload())
            || self
                .api_answers
                .as_ref()
                .is_some_and(|api| api.open && api.requires_reload())
    }

    /// Refresh settings is offered only where the reread applies: an idle
    /// primary panel with no save still in flight.
    pub(crate) fn can_reload_settings(&self) -> bool {
        !self.session_running
            && self.settings.is_none()
            && self.preparation.is_some()
            && !self.awaiting_save_receipt()
    }

    /// The page on screen opens with the meeting that broke off.
    fn page_tells_kept_words(&self) -> bool {
        self.can_open_setup_editor()
            && self
                .preparation
                .as_ref()
                .is_some_and(|prep| preparation::tells_what_is_left(prep, self))
    }

    /// What is left of the meeting that broke off, for the page that opens
    /// with it.
    pub(crate) fn kept_words_told(&self, language: MeetingLanguage) -> Option<String> {
        let tr = |english, russian| text(language, english, russian);
        let kept = self.kept_words.as_ref()?;
        let (title, body) = if kept.copied {
            copied_words(language)
        } else {
            (
                kept.title(language),
                tr(
                    "Copy the text to keep it: Freely loses it when you quit.",
                    "Скопируйте текст, чтобы он не пропал: после выхода из Freely его не вернуть.",
                ),
            )
        };
        Some(joined(title, body))
    }

    /// Copies what is left of the meeting that broke off.
    pub(crate) fn copy_kept_button(
        &self,
        language: MeetingLanguage,
        accessibility: Option<&AccessibilityFrame>,
    ) -> Option<Stateful<Div>> {
        self.kept_words.as_ref()?;
        let (action, label, glyph) = copy_kept_words(language);
        Some(self.chrome_button(action, label, glyph, accessibility))
    }

    /// Messages, the most serious first. The first one is the header status.
    pub(super) fn notices(&self, language: MeetingLanguage) -> Vec<Notice> {
        let tr = |english, russian| text(language, english, russian);
        let mut notices = Vec::new();
        if let Some(kept) = self
            .kept_words
            .as_ref()
            .filter(|_| !self.session_running && !self.page_tells_kept_words())
        {
            let copy = copy_kept_words(language);
            let (tone, title, body, actions) = if kept.copied {
                let (title, body) = copied_words(language);
                (Tone::Success, title, body, vec![copy])
            } else if kept.asked {
                (
                    Tone::Warning,
                    tr("Forget this transcript?", "Забыть этот транскрипт?"),
                    tr("There is no other copy of it.", "Другой его копии нет."),
                    vec![
                        copy,
                        (
                            ChromeAction::ForgetOnlyCopy,
                            tr("Forget it", "Забыть"),
                            Icon::Trash,
                        ),
                    ],
                )
            } else {
                (
                    Tone::Warning,
                    kept.title(language),
                    tr(
                        "The meeting closed before it could be saved. Copy the text to keep it: Freely loses it when you quit.",
                        "Встреча закрылась до сохранения. Скопируйте текст, чтобы он не пропал: после выхода из Freely его не вернуть.",
                    ),
                    vec![copy],
                )
            };
            notices.push(Notice {
                tone,
                title: title.into(),
                body: Some(body),
                status: title.into(),
                actions,
                dismiss: Some(ChromeAction::ForgetKeptWords),
            });
        }
        if self.position_error {
            notices.push(Notice {
                tone: Tone::Danger,
                title: tr(
                    "Could not save the position lock",
                    "Не удалось сохранить блокировку положения",
                )
                .into(),
                body: Some(if self.position_locked {
                    tr(
                        "Freely stays where it is until the change is saved.",
                        "Freely остаётся на месте, пока изменение не сохранится.",
                    )
                } else {
                    tr(
                        "Freely can still be moved until the change is saved.",
                        "Freely можно двигать, пока изменение не сохранится.",
                    )
                }),
                status: tr(
                    "Could not save the position lock. Try again.",
                    "Не удалось сохранить блокировку положения. Повторите попытку.",
                )
                .into(),
                actions: self
                    .can_set_position_lock(!self.position_locked)
                    .then_some((
                        ChromeAction::RetryPositionLock,
                        tr("Try again", "Повторить"),
                        Icon::Retry,
                    ))
                    .into_iter()
                    .collect(),
                dismiss: Some(ChromeAction::DismissPositionError),
            });
        }
        if self.settings_error {
            // During a meeting there is no Try again here; Actions opens the
            // same Settings pages.
            let (body, status) = if self.session_running {
                (
                    Some(tr(
                        "Choose it again from Actions.",
                        "Выберите их снова в «Действиях».",
                    )),
                    tr(
                        "Could not open Settings. Choose it again from Actions.",
                        "Не удалось открыть настройки. Выберите их снова в «Действиях».",
                    ),
                )
            } else {
                (
                    Some(tr(
                        "Your settings are as you left them.",
                        "Сами настройки не изменились.",
                    )),
                    tr(
                        "Could not open Settings. Try again.",
                        "Не удалось открыть настройки. Повторите попытку.",
                    ),
                )
            };
            notices.push(Notice {
                tone: Tone::Danger,
                title: tr("Could not open Settings", "Не удалось открыть настройки").into(),
                body,
                status: status.into(),
                actions: (!self.session_running)
                    .then_some((
                        ChromeAction::OpenSettings,
                        tr("Try again", "Повторить"),
                        Icon::Retry,
                    ))
                    .into_iter()
                    .collect(),
                dismiss: Some(ChromeAction::DismissSettingsError),
            });
        }
        if let Some(update) = self.visible_update() {
            let (tone, action) = match update {
                UpdateNotice::Checking => (Tone::Neutral, None),
                UpdateNotice::Finished(UpdateStatus::Current) => (Tone::Success, None),
                UpdateNotice::Finished(UpdateStatus::Available(_)) => (
                    Tone::Accent,
                    Some((
                        ChromeAction::OpenReleases,
                        tr("Open release page", "Открыть страницу выпуска"),
                        Icon::External,
                    )),
                ),
                UpdateNotice::Finished(UpdateStatus::Unpublished) => (Tone::Neutral, None),
                UpdateNotice::Failed => (
                    Tone::Warning,
                    Some((
                        ChromeAction::RetryUpdateCheck,
                        tr("Try again", "Повторить"),
                        Icon::Retry,
                    )),
                ),
            };
            let label = update.label(language);
            notices.push(Notice {
                tone,
                title: label.clone().into(),
                body: match update {
                    UpdateNotice::Finished(UpdateStatus::Available(_)) => Some(tr(
                        "Download it from the release page when it suits you.",
                        "Скачайте её со страницы выпуска, когда будет удобно.",
                    )),
                    UpdateNotice::Failed => Some(tr(
                        "Check the internet connection, then try again.",
                        "Проверьте подключение к интернету и повторите.",
                    )),
                    _ => None,
                },
                status: label,
                actions: action.into_iter().collect(),
                dismiss: (!matches!(update, UpdateNotice::Checking))
                    .then_some(ChromeAction::DismissUpdate),
            });
        }
        if self.reload_required()
            && self.can_reload_settings()
            && !self.reload_dismissed
            && !self.editor_tells_reload()
            && !self.page_tells_reload()
        {
            let title = tr(
                "Your last change may not be saved",
                "Последнее изменение могло не сохраниться",
            );
            notices.push(Notice {
                tone: Tone::Warning,
                title: title.into(),
                body: Some(tr(
                    "Refresh settings to see what Freely has saved.",
                    "Обновите настройки, чтобы увидеть, что сохранил Freely.",
                )),
                status: title.into(),
                actions: vec![(
                    ChromeAction::ReloadSettings,
                    tr("Refresh settings", "Обновить настройки"),
                    Icon::Refresh,
                )],
                dismiss: Some(ChromeAction::DismissReload),
            });
        }
        notices.sort_by_key(|notice| match notice.tone {
            Tone::Danger => 0,
            Tone::Warning => 1,
            _ => 2,
        });
        notices
    }

    /// The messages in the page flow, with one text element that reads them
    /// all. The most serious one is a pane. Good news and everything that
    /// can wait is a quiet line, and in a small panel so is every message,
    /// because a pane would push out what the person reads. A meeting shows
    /// one message at a time.
    pub(super) fn notice_stack(
        &self,
        notices: Vec<Notice>,
        language: MeetingLanguage,
        small_panel: bool,
        width: Pixels,
        accessibility: Option<&AccessibilityFrame>,
    ) -> Option<Div> {
        if notices.is_empty() || !self.toasts_allowed() {
            return None;
        }
        let theme = theme();
        let spoken = notices
            .iter()
            .map(|notice| match notice.body {
                Some(body) => joined(&notice.title, body),
                None => notice.title.to_string(),
            })
            .collect::<Vec<_>>()
            .join("\n");
        // Beside a fix the words need about half of the panel.
        let small = small_panel || f32::from(width) < 600.0 * self.text_scale();
        let (most, pane) = self.notice_room(small);
        let waiting = notices.len().saturating_sub(most);
        // The lines under a pane take its columns, so the icons, the words
        // and the crosses stand under one another.
        let under = pane && notices[0].needs_the_person();
        Some(
            div()
                .flex()
                .flex_col()
                .flex_none()
                .gap(px(space::S))
                .relative()
                .when_some(accessibility, |stack, frame| {
                    stack.child(frame.marker(
                        Target::Notices,
                        text(language, "Messages", "Сообщения").into(),
                        Some(spoken),
                    ))
                })
                .children(
                    notices
                        .into_iter()
                        .take(most)
                        .enumerate()
                        .map(|(place, notice)| {
                            let quiet = !pane || place > 0 || !notice.needs_the_person();
                            self.notice(notice, language, quiet, accessibility).when(
                                under && place > 0,
                                |line| {
                                    line.pl(px(space::L + 1.))
                                        .pr(px(space::M))
                                        .gap(px(space::M))
                                },
                            )
                        }),
                )
                .when(waiting > 0, |stack| {
                    stack.child(
                        kit::help(theme, waiting_words(waiting, language)).pl(px(if under {
                            space::L + 1.
                        } else {
                            space::XS
                        })),
                    )
                }),
        )
    }

    /// How many messages show at once, and whether the first may be a pane.
    fn notice_room(&self, small: bool) -> (usize, bool) {
        let most = if self.session_running { 1 } else { usize::MAX };
        (most, !small)
    }

    fn notice(
        &self,
        notice: Notice,
        language: MeetingLanguage,
        quiet: bool,
        accessibility: Option<&AccessibilityFrame>,
    ) -> Div {
        let dismiss = notice.dismiss.map(|dismiss| {
            self.dismiss_button(dismiss, &notice.title, language, accessibility)
                .into_any_element()
        });
        let fixes = notice
            .actions
            .into_iter()
            .map(|(action, label, glyph)| {
                self.chrome_button(action, label, glyph, accessibility)
                    .into_any_element()
            })
            .collect();
        let message = PageMessage {
            tone: notice.tone,
            title: notice.title,
            body: notice.body.map(Into::into),
            fixes,
            dismiss,
        };
        if quiet {
            message.line(theme())
        } else {
            message.pane(theme())
        }
    }

    /// A labelled chrome action: Try again, Open release page, Refresh settings
    /// or Show in Finder. Surfaces whose copy asks for a fresh read place
    /// [`Self::reload_button`] beside it instead.
    pub(crate) fn chrome_button(
        &self,
        action: ChromeAction,
        label: &'static str,
        glyph: Icon,
        accessibility: Option<&AccessibilityFrame>,
    ) -> Stateful<Div> {
        let send = self.send.clone();
        kit::button(action.id(), label)
            .icon(glyph)
            .role(Role::Secondary)
            .size(Size::Small)
            .build(theme())
            .on_click(move |_, _, _| {
                let _ = send.send(Message::Chrome(action));
            })
            .relative()
            .when_some(accessibility, |button, frame| {
                button.child(frame.choice_marker(
                    format!("freely-{}", action.id()),
                    label.into(),
                    Choice::Chrome(action),
                ))
            })
    }

    /// Recovery copy for saved settings that only a fresh read settles. The
    /// button stands beside it in the panel. The Settings window cannot read
    /// them again itself, so there the copy starts with closing Settings.
    pub(crate) fn reload_copy(&self, language: MeetingLanguage) -> &'static str {
        reload_copy(self.settings.is_some(), language)
    }

    /// Refresh settings beside copy that asks for a fresh read. Enabled while
    /// the panel can reread; while a save is still on its way it stays,
    /// disabled, with the reason. Not offered in the Settings window or
    /// during a meeting. `place` keeps the element and VoiceOver ids unique
    /// when the header notice offers the same action.
    pub(crate) fn reload_button(
        &self,
        place: &'static str,
        language: MeetingLanguage,
        accessibility: Option<&AccessibilityFrame>,
    ) -> Option<Stateful<Div>> {
        let theme = theme();
        let label = text(language, "Refresh settings", "Обновить настройки");
        let id = format!("{}-{place}", ChromeAction::ReloadSettings.id());
        if self.can_reload_settings() {
            let send = self.send.clone();
            return Some(
                kit::button(SharedString::from(id.clone()), label)
                    .icon(Icon::Refresh)
                    .role(Role::Secondary)
                    .size(Size::Small)
                    .build(theme)
                    .on_click(move |_, _, _| {
                        let _ = send.send(Message::Chrome(ChromeAction::ReloadSettings));
                    })
                    .relative()
                    .when_some(accessibility, |button, frame| {
                        button.child(frame.choice_marker(
                            format!("freely-{id}"),
                            label.into(),
                            Choice::Chrome(ChromeAction::ReloadSettings),
                        ))
                    }),
            );
        }
        (!self.session_running && self.settings.is_none() && self.preparation.is_some()).then(
            || {
                let reason = text(
                    language,
                    "Available when saving finishes",
                    "Станет доступно после сохранения",
                );
                kit::button(SharedString::from(id.clone()), label)
                    .icon(Icon::Refresh)
                    .size(Size::Small)
                    .disabled(true)
                    .build(theme)
                    .tooltip(kit::tooltip(theme, reason))
                    // The same node as the enabled button, dimmed, with
                    // its reason.
                    .relative()
                    .when_some(accessibility, |button, frame| {
                        button.child(
                            frame.choice_marker_with_state(
                                format!("freely-{id}"),
                                format!("{label} · {reason}"),
                                Choice::Chrome(ChromeAction::ReloadSettings),
                                crate::native::meeting_accessibility::ControlState::button()
                                    .enabled(false),
                            ),
                        )
                    })
            },
        )
    }

    /// A status line that asks for a fresh read, with Refresh settings
    /// beside it where the panel offers it.
    pub(crate) fn reload_line(
        &self,
        place: &'static str,
        tone: Tone,
        copy: impl Into<SharedString>,
        language: MeetingLanguage,
        accessibility: Option<&AccessibilityFrame>,
    ) -> Div {
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(space::M))
            .child(
                kit::status_line(theme(), tone, copy)
                    .flex_1()
                    .min_w(rems(12.)),
            )
            .children(self.reload_button(place, language, accessibility))
    }

    /// Close one message. VoiceOver hears which one, since several close
    /// buttons can show at once.
    fn dismiss_button(
        &self,
        action: ChromeAction,
        title: &str,
        language: MeetingLanguage,
        accessibility: Option<&AccessibilityFrame>,
    ) -> Stateful<Div> {
        let theme = theme();
        let label = text(language, "Dismiss", "Закрыть");
        let spoken = format!("{label}: {title}");
        let send = self.send.clone();
        kit::icon_button(action.id(), Icon::Close)
            .size(Size::Small)
            .build(theme)
            .tooltip(kit::tooltip(theme, label))
            .on_click(move |_, _, _| {
                let _ = send.send(Message::Chrome(action));
            })
            .relative()
            .when_some(accessibility, |button, frame| {
                button.child(frame.choice_marker(
                    format!("freely-{}", action.id()),
                    spoken,
                    Choice::Chrome(action),
                ))
            })
    }

    /// Keeps the words of a meeting that is gone without anybody ending it,
    /// `next` being the first thing the host says after it.
    pub(super) fn keep_lost_words(&mut self, running: bool, next: &SessionSnapshot) {
        if running {
            // Text that was copied is somewhere else by now.
            self.kept_words.take_if(|kept| kept.copied);
            return;
        }
        let lost = self.session_running
            && next.status == SessionStatus::Failed
            && self.session.status.is_active()
            && !self.meeting_ui.ended
            && !self.session.transcript.is_empty();
        if lost {
            let lines = &self.session.transcript;
            let mut text = transcript_text(lines, self.settings_language());
            let mut whole = self.session.transcript_segments <= lines.len();
            // The words of an earlier meeting that nobody has copied yet.
            if let Some(before) = self.kept_words.take().filter(|kept| !kept.copied) {
                text = format!("{}\n\n{text}", before.text);
                whole &= before.whole;
            }
            self.kept_words = Some(KeptWords {
                text,
                whole,
                copied: false,
                asked: false,
            });
        }
    }

    /// Whether this panel has the only copy of a meeting's words. Return, on
    /// its way to a question field that is gone, must not start the next
    /// meeting over them.
    pub(crate) fn keeps_the_only_copy(&self) -> bool {
        self.kept_words.as_ref().is_some_and(|kept| !kept.copied)
    }

    /// Applies a chrome action that needs only this view. The runtime
    /// handles the ones that cross the host pipe or open windows.
    pub(crate) fn chrome_action(&mut self, action: ChromeAction, cx: &mut Context<Self>) {
        match action {
            ChromeAction::DismissPositionError => self.position_error = false,
            ChromeAction::DismissSettingsError => self.settings_error = false,
            ChromeAction::DismissUpdate => {
                if matches!(
                    self.update_notice,
                    Some(UpdateNotice::Finished(_) | UpdateNotice::Failed)
                ) {
                    self.update_notice = None;
                }
            }
            ChromeAction::DismissReload => self.reload_dismissed = true,
            ChromeAction::OpenReleases => {
                if !self.session_running
                    && matches!(
                        self.update_notice,
                        Some(UpdateNotice::Finished(UpdateStatus::Available(_)))
                    )
                {
                    cx.open_url(RELEASES_URL);
                }
            }
            ChromeAction::RevealDiagnostics => {
                if let Some(path) = self.diagnostics_report() {
                    cx.reveal_path(std::path::Path::new(path));
                }
            }
            ChromeAction::CopyKeptWords => {
                if let Some(kept) = &mut self.kept_words {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(kept.text.clone()));
                    kept.copied = true;
                }
            }
            ChromeAction::ForgetKeptWords => match &mut self.kept_words {
                // The first press asks, and a second one takes that back.
                Some(kept) if !kept.copied => kept.asked = !kept.asked,
                kept => *kept = None,
            },
            ChromeAction::ForgetOnlyCopy => {
                self.kept_words.take_if(|kept| kept.asked);
            }
            ChromeAction::RetryPositionLock
            | ChromeAction::OpenSettings
            | ChromeAction::RetryUpdateCheck
            | ChromeAction::ReloadSettings => return,
        }
        cx.notify();
    }
}

/// See [`PanelView::reload_copy`]. `in_settings` is true while the Settings
/// window is open; the panel is hidden then.
pub(crate) fn reload_copy(in_settings: bool, language: MeetingLanguage) -> &'static str {
    if in_settings {
        text(
            language,
            "Settings may have changed. Close Settings, then choose Refresh settings.",
            "Настройки могли измениться. Закройте настройки и нажмите «Обновить настройки».",
        )
    } else {
        text(
            language,
            "Settings may have changed. Refresh them to see what is saved.",
            "Настройки могли измениться. Обновите их, чтобы увидеть, что сохранено.",
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::tests::active_panel;

    fn idle_guide() -> PanelView {
        let mut view = active_panel(Default::default());
        view.session_running = false;
        view.preparation
            .as_mut()
            .unwrap()
            .choices
            .onboarding_completed = false;
        view
    }

    #[test]
    fn an_update_waits_until_an_editor_is_closed() {
        let mut view = idle_guide();
        view.update_notice = Some(UpdateNotice::Failed);
        assert!(view.visible_update().is_some());
        let editors: [fn(&mut PanelView, bool); 4] = [
            |view, open| view.chatgpt_settings.open = open,
            |view, open| view.grok_build_settings.open = open,
            |view, open| view.cloud_speech.open = open,
            |view, open| view.custom_answers.open = open,
        ];
        for set_open in editors {
            set_open(&mut view, true);
            assert!(view.visible_update().is_none());
            set_open(&mut view, false);
            assert!(view.visible_update().is_some());
        }
    }

    #[test]
    fn voiceover_reads_the_most_important_message_with_its_pinned_words() {
        let mut view = idle_guide();
        view.update_notice = Some(UpdateNotice::Failed);
        let notices = view.notices(MeetingLanguage::English);
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].status, "Could not check for updates");
        assert_eq!(notices[0].tone, Tone::Warning);
        assert_eq!(
            notices[0].actions[0].0,
            ChromeAction::RetryUpdateCheck,
            "a failed check offers another"
        );
        view.position_error = true;
        view.position_locked = true;
        let notices = view.notices(MeetingLanguage::Russian);
        assert!(notices[0].status.starts_with("Не удалось сохранить"));
        assert_eq!(notices[0].actions[0].0, ChromeAction::RetryPositionLock);
        assert_eq!(notices[1].status, "Не удалось проверить обновления");
        // A change that may be lost comes before the news of a version.
        view.position_error = false;
        view.update_notice = Some(UpdateNotice::Finished(UpdateStatus::Available(
            "v1.3.0".into(),
        )));
        view.text_size.error = Some(freely_mac_host::protocol::TextSizeError::ReloadRequired);
        let notices = view.notices(MeetingLanguage::English);
        assert_eq!(notices[0].actions[0].0, ChromeAction::ReloadSettings);
        assert_eq!(notices[1].actions[0].0, ChromeAction::OpenReleases);
    }

    #[test]
    fn settings_that_failed_in_a_meeting_point_to_actions() {
        let mut view = idle_guide();
        view.settings_error = true;
        let before = view.notices(MeetingLanguage::English);
        assert_eq!(before[0].status, "Could not open Settings. Try again.");
        assert_eq!(before[0].actions[0].0, ChromeAction::OpenSettings);

        let mut view = active_panel(SessionSnapshot {
            status: SessionStatus::Running,
            ..Default::default()
        });
        view.settings_error = true;
        for (language, status) in [
            (
                MeetingLanguage::English,
                "Could not open Settings. Choose it again from Actions.",
            ),
            (
                MeetingLanguage::Russian,
                "Не удалось открыть настройки. Выберите их снова в «Действиях».",
            ),
        ] {
            let notices = view.notices(language);
            assert_eq!(notices[0].status, status);
            assert!(notices[0].actions.is_empty(), "no Try again in a meeting");
            assert!(notices[0].body.is_some());
        }
    }

    #[test]
    fn update_results_use_a_tone_for_their_outcome() {
        let mut view = idle_guide();
        for (notice, tone, action) in [
            (UpdateNotice::Checking, Tone::Neutral, None),
            (
                UpdateNotice::Finished(UpdateStatus::Current),
                Tone::Success,
                None,
            ),
            (
                UpdateNotice::Finished(UpdateStatus::Available("v1.3.0".into())),
                Tone::Accent,
                Some(ChromeAction::OpenReleases),
            ),
            (
                UpdateNotice::Finished(UpdateStatus::Unpublished),
                Tone::Neutral,
                None,
            ),
        ] {
            let checking = matches!(notice, UpdateNotice::Checking);
            view.update_notice = Some(notice);
            let shown = view.notices(MeetingLanguage::English);
            assert_eq!(shown[0].tone, tone);
            assert_eq!(shown[0].actions.first().map(|action| action.0), action);
            assert_eq!(shown[0].dismiss.is_none(), checking);
        }
        // The link has the words of both Settings pages and of Windows.
        view.update_notice = Some(UpdateNotice::Finished(UpdateStatus::Available(
            "v1.3.0".into(),
        )));
        for (language, label) in [
            (MeetingLanguage::English, "Open release page"),
            (MeetingLanguage::Russian, "Открыть страницу выпуска"),
        ] {
            assert_eq!(view.notices(language)[0].actions[0].1, label);
        }
        // An open editor with its own form hides the update, as before.
        view.custom_answers.open = true;
        assert!(view.notices(MeetingLanguage::English).is_empty());
    }

    #[test]
    fn one_message_tells_about_a_meeting_that_broke_off() {
        let mut view = active_panel(SessionSnapshot {
            status: SessionStatus::Failed,
            error: Some("Freely session exited unexpectedly".into()),
            ..Default::default()
        });
        view.session_running = false;
        let prep = view.preparation.as_mut().unwrap();
        prep.meeting_ran = true;
        prep.page = crate::view::welcome::SetupPage::Preparation;
        view.kept_words = Some(KeptWords {
            text: "You\nWe ship on Friday.".into(),
            whole: true,
            copied: false,
            asked: false,
        });
        let notices = |view: &PanelView| view.notices(MeetingLanguage::English).len();
        let told = |view: &PanelView| view.kept_words_told(MeetingLanguage::English).unwrap();
        // The page that explains it says what is left, so no message repeats it.
        assert_eq!(notices(&view), 0);
        assert!(told(&view).starts_with("The transcript is still here. Copy the text"));
        view.kept_words.as_mut().unwrap().copied = true;
        assert!(told(&view).starts_with("Transcript copied. "));
        view.kept_words.as_mut().unwrap().copied = false;
        // Over a page of choices or an editor the words have their message.
        let prep = view.preparation.as_mut().unwrap();
        prep.expanded = Some(preparation::Section::Audio);
        assert_eq!(notices(&view), 1);
        view.preparation.as_mut().unwrap().expanded = None;
        view.cloud_speech.open = true;
        assert_eq!(notices(&view), 1);
        view.cloud_speech.open = false;
        assert_eq!(notices(&view), 0);
        // So do they once the explanation is put away.
        let error = view.session.error.clone();
        assert!(!matches!(
            view.header_state(MeetingLanguage::English),
            super::super::header::HeaderState::Brand
        ));
        view.preparation.as_mut().unwrap().dismissed_error = error;
        assert_eq!(notices(&view), 1);
        assert!(matches!(
            view.header_state(MeetingLanguage::English),
            super::super::header::HeaderState::Brand
        ));
    }

    #[test]
    fn a_meeting_that_breaks_off_leaves_its_words() {
        use freely_mac_host::protocol::TranscriptLine;
        let meeting = SessionSnapshot {
            status: SessionStatus::Running,
            transcript: vec![TranscriptLine {
                source: "You".into(),
                text: "We ship on Friday.".into(),
                timing: None,
                scene: None,
            }],
            transcript_segments: 1,
            ..Default::default()
        };
        let gone = || SessionSnapshot {
            status: SessionStatus::Failed,
            error: Some("Freely session exited unexpectedly".into()),
            ..Default::default()
        };
        let title = |view: &PanelView| {
            view.notices(MeetingLanguage::English)
                .first()
                .map(|notice| notice.title.to_string())
        };
        let mut view = active_panel(meeting.clone());
        view.update_session(false, gone());
        assert_eq!(
            view.kept_words.as_ref().map(|kept| kept.text.as_str()),
            Some("You\nWe ship on Friday.")
        );
        assert_eq!(
            title(&view).as_deref(),
            Some("The transcript is still here")
        );
        // The header names what happened, and not a failed start.
        assert_eq!(
            view.meeting_state(MeetingLanguage::English).label,
            "Stopped"
        );
        assert!(view.keeps_the_only_copy());
        // The words outlive the next meeting, and a second crash adds to them.
        view.update_session(true, meeting.clone());
        assert!(view.notices(MeetingLanguage::English).is_empty());
        view.update_session(false, gone());
        assert_eq!(
            view.kept_words.as_ref().map(|kept| kept.text.as_str()),
            Some("You\nWe ship on Friday.\n\nYou\nWe ship on Friday.")
        );
        // A copied transcript is in safe hands, so a meeting ends it.
        view.kept_words.as_mut().unwrap().copied = true;
        view.update_session(true, meeting.clone());
        assert!(view.kept_words.is_none());
        // Someone who ended the meeting has chosen what stays of it.
        view.meeting_ui.ended = true;
        view.update_session(false, gone());
        assert!(view.kept_words.is_none());
        // Only the newest part of a long meeting reaches the panel.
        let mut long = active_panel(SessionSnapshot {
            transcript_segments: 900,
            ..meeting
        });
        long.update_session(false, gone());
        assert_eq!(
            title(&long).as_deref(),
            Some("The end of the transcript is still here")
        );
    }

    #[test]
    fn only_a_message_with_something_to_do_is_a_pane() {
        let mut view = idle_guide();
        for (notice, pane) in [
            (UpdateNotice::Checking, false),
            (UpdateNotice::Finished(UpdateStatus::Current), false),
            (UpdateNotice::Finished(UpdateStatus::Unpublished), false),
            (
                UpdateNotice::Finished(UpdateStatus::Available("v1.3.0".into())),
                true,
            ),
            (UpdateNotice::Failed, true),
        ] {
            view.update_notice = Some(notice);
            for language in [MeetingLanguage::English, MeetingLanguage::Russian] {
                let shown = &view.notices(language)[0];
                assert_eq!(shown.needs_the_person(), pane);
                // A pane says what to do. A quiet line has no room for it.
                assert_eq!(shown.body.is_some(), pane);
            }
        }
    }

    #[test]
    fn a_meeting_shows_one_message() {
        assert_eq!(idle_guide().notice_room(false), (usize::MAX, true));
        assert_eq!(idle_guide().notice_room(true), (usize::MAX, false));
        let view = active_panel(SessionSnapshot {
            status: SessionStatus::Running,
            ..Default::default()
        });
        assert_eq!(view.notice_room(false), (1, true));
    }

    #[test]
    fn native_fields_and_overlays_turn_toasts_into_a_header_line() {
        let mut view = idle_guide();
        assert!(view.toasts_allowed() && !view.notice_in_header());
        view.cloud_speech.open = true;
        assert!(!view.toasts_allowed() && view.notice_in_header());
        view.cloud_speech.open = false;
        view.custom_answers.open = true;
        assert!(!view.toasts_allowed() && view.notice_in_header());
        view.custom_answers.open = false;
        let mut api = crate::view::api_answers::ApiAnswers::new(None);
        api.open = true;
        view.api_answers = Some(api);
        assert!(!view.toasts_allowed() && view.notice_in_header());
        view.api_answers = None;
        let mut local = crate::view::local_answers::LocalAnswers::new(None);
        local.open = true;
        view.local_answers = Some(local);
        assert!(!view.toasts_allowed() && view.notice_in_header());
        view.local_answers = None;
        // GPUI-only editors keep the messages in the page flow.
        view.grok_build_settings.open = true;
        assert!(view.toasts_allowed());
        view.grok_build_settings.open = false;
        view.compact_meeting = true;
        assert!(!view.toasts_allowed() && !view.notice_in_header());
        // The End page keeps the meeting state in the header.
        let mut view = active_panel(SessionSnapshot::default());
        view.confirm_end();
        assert!(!view.toasts_allowed() && !view.notice_in_header());
    }

    #[test]
    fn reload_copy_points_at_the_button_in_the_panel_and_at_closing_settings() {
        for (language, label) in [
            (MeetingLanguage::English, "Refresh settings"),
            (MeetingLanguage::Russian, "«Обновить настройки»"),
        ] {
            // The button stands beside the words in the panel.
            assert!(!reload_copy(false, language).contains(label));
            assert!(reload_copy(true, language).contains(label));
        }
    }

    #[test]
    fn reload_settings_is_offered_between_meetings_only() {
        let view = idle_guide();
        assert!(view.can_reload_settings());
        assert!(view
            .reload_button("test", MeetingLanguage::English, None)
            .is_some());
        let running = active_panel(SessionSnapshot {
            status: SessionStatus::Running,
            ..Default::default()
        });
        assert!(running.session_running);
        assert!(running
            .reload_button("test", MeetingLanguage::English, None)
            .is_none());
    }

    #[test]
    fn a_page_whose_row_offers_the_reload_leaves_the_message_out() {
        use crate::view::welcome::SetupPage;
        use freely_mac_host::protocol::TextSizeError;
        let mut view = idle_guide();
        view.preparation.as_mut().unwrap().lose_speech_save();
        let told = |view: &PanelView| view.notices(MeetingLanguage::English).len();
        for (page, messages) in [
            (SetupPage::Welcome, 1),
            (SetupPage::Audio, 1),
            (SetupPage::Speech, 0),
            (SetupPage::Answers, 1),
            (SetupPage::Ready, 0),
            (SetupPage::Preparation, 0),
        ] {
            view.preparation.as_mut().unwrap().page = page;
            assert!(view.reload_required());
            assert_eq!(told(&view), messages, "{page:?}");
        }
        // Text size has no row on Prepare, so only the message tells.
        view.text_size.error = Some(TextSizeError::ReloadRequired);
        assert_eq!(told(&view), 1);
    }

    #[test]
    fn an_uncertain_connection_is_told_once_by_its_open_editor() {
        use crate::view::grok_build_settings::Action;
        use freely_mac_host::protocol::{
            GrokBuildSettingsEvent as Event, GrokBuildSettingsFailure as Failure, PanelEvent,
        };
        let mut view = idle_guide();
        let grok = &mut view.grok_build_settings;
        grok.action(Action::Open);
        let Some(PanelEvent::GrokBuildSettings { request_id, .. }) = grok.action(Action::Catalog)
        else {
            panic!("expected a request for models")
        };
        assert!(view.settled_editor().is_none());
        let grok = &mut view.grok_build_settings;
        grok.received(request_id, Event::Failed(Failure::ReloadRequired));
        assert!(view.reload_required());
        assert!(view.settled_editor().is_none(), "it stays to be read");
        assert!(view.notices(MeetingLanguage::English).is_empty());
        view.grok_build_settings.open = false;
        let notices = view.notices(MeetingLanguage::English);
        assert_eq!(notices[0].actions[0].0, ChromeAction::ReloadSettings);
    }
}
