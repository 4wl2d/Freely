//! Shared first-run and returning-user primary actions. A delayed Cancel
//! belongs only to the pending start it was drawn for.
//!
//! Each setup surface has one primary action. [`PanelView::setup_primary_action`]
//! names it, and the button, its VoiceOver marker and the Return key all
//! send the same message, so they cannot disagree.
use super::page::{self, snug, Adaptive, Fit, Headline};
use super::setup::start_status;
use super::speech::ChoiceList;
use super::{Choice, Preparation};
use crate::appearance::{scaled_length, theme};
use crate::model::{ModelAction, ModelControl, ModelControlOrigin};
use crate::native::meeting_accessibility::{Choice as Pressed, Frame, Target};
use crate::view::{meant, text, welcome::Action, welcome::SetupPage, PanelView};
use crate::Message;
use freely_desktop::icons::{icon_sized, Icon};
use freely_desktop::kit::{self, Role, Size};
use freely_desktop::onboarding::Step;
use freely_desktop::theme::space;
use freely_mac_host::protocol::MeetingLanguage;
use gpui::{div, prelude::*, px, rems, Div, Stateful};

type Button = Stateful<Div>;

/// The message behind a setup surface's primary action.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum PrimaryAction {
    Welcome(Action),
    Start,
    Model(ModelControl),
}

impl PrimaryAction {
    pub(crate) fn message(self) -> Message {
        match self {
            Self::Welcome(action) => Message::Welcome(action),
            Self::Start => Message::RequestStartPrepared,
            Self::Model(control) => Message::ModelControl(control),
        }
    }
}

impl PanelView {
    /// The enabled primary action of the current setup page: the action
    /// Return activates while no control has focus. None when the primary
    /// is disabled, during a start, or while an editor replaces the page.
    pub(crate) fn setup_primary_action(&self) -> Option<PrimaryAction> {
        let prep = self.preparation.as_ref()?;
        if self.session_running || prep.submitting || !self.can_open_setup_editor() {
            return None;
        }
        self.page_primary_action(prep)
    }

    /// What Return does on the page: its enabled primary action, or the next
    /// step of the editor that covers it.
    pub(crate) fn page_step(&self) -> Option<Message> {
        if self.session_running || self.settings.is_some() {
            return None;
        }
        if self.connection_editor_open() || self.meeting_context.notes_open() {
            return self.on_return.get().map(Pressed::message);
        }
        self.setup_primary_action()
            .filter(|action| *action != PrimaryAction::Start || !self.keeps_the_only_copy())
            .map(PrimaryAction::message)
    }

    /// The page's primary as drawn. Activation is guarded again where the
    /// message is handled, so the button can stay visible behind Settings.
    pub(super) fn page_primary_action(&self, prep: &Preparation) -> Option<PrimaryAction> {
        use SetupPage::*;
        let welcome = |action| Some(PrimaryAction::Welcome(action));
        match prep.page {
            Welcome => welcome(Action::SetUpAudio),
            Audio if prep.selected_audio_available() => welcome(Action::ConfirmAudio),
            Audio => None,
            Models => welcome(Action::Back(Models)),
            Speech if self.speech_step_done(prep) => welcome(Action::ConfirmSpeech),
            Speech => self
                .model_control(ModelControlOrigin::Preparation)
                .filter(|control| control.action != ModelAction::Cancel)
                .map(PrimaryAction::Model),
            Answers if self.selected_answer_details().is_some() => welcome(Action::UseAi),
            // A saved connection that only needs a fresh read is not
            // replaced by a new one; Refresh settings is the way on.
            Answers if self.answer_settings_require_reload() => None,
            Answers => welcome(Action::ConnectAi),
            AnswerConnections => self
                .selected_answer_details()
                .and_then(|_| welcome(Action::UseAi)),
            Ready | Preparation => {
                (!prep.submitting && self.can_request_start()).then_some(PrimaryAction::Start)
            }
        }
    }
}

/// The page's one primary action, in the water at the right. A long label
/// wraps instead of clipping at large text sizes.
fn large(button: kit::Button) -> Button {
    button
        .role(Role::Primary)
        .size(Size::Large)
        .build(theme())
        .flex_shrink()
        .min_w(scaled_length(120.))
        // Room above and under a label that takes two lines.
        .py(px(space::XS))
}

/// A primary that goes on to the next page. The arrow gives its room to the
/// words when they need it.
fn forward(id: &'static str, label: &'static str, disabled: bool) -> Button {
    large(kit::button(id, label).disabled(disabled)).child(page::adaptive(|room, _| {
        if room.narrow() {
            // Out of the flow, so it leaves no gap beside the words.
            div().absolute()
        } else {
            div().child(icon_sized(Icon::ArrowRight, rems(1.125)))
        }
    }))
}

/// A primary that ends a side page and returns to the step it belongs to.
pub(super) fn finish(id: &'static str, label: &'static str, disabled: bool) -> Button {
    large(kit::button(id, label).disabled(disabled))
}

pub(super) fn primary(id: &'static str, label: &'static str) -> Button {
    forward(id, label, false)
}

/// A primary that cannot run yet. It stays visible, leaves the tab order
/// and is paired with its reason in the water.
pub(super) fn disabled_primary(id: &'static str, label: &'static str) -> Button {
    forward(id, label, true)
}

/// A second way on beside the primary, such as Not now or Cancel start. One
/// that has to wait stays visible and leaves the tab order; its reason is in
/// the water.
pub(super) fn secondary(id: &'static str, label: &'static str, disabled: bool) -> Button {
    kit::button(id, label)
        .role(Role::Secondary)
        .disabled(disabled)
        .build(theme())
        .flex_shrink()
        .min_w_0()
}

#[cfg(test)]
#[test]
fn primary_control_can_mount_with_focus_hover_and_click() {
    let _ = primary("onboarding-action", "Continue")
        .relative()
        .on_click(|_, _, _| {});
    let _ = page::way_back("back", "Back", false)
        .relative()
        .on_click(|_, _, _| {});
    let _ = disabled_primary("next", "Continue");
    let _ = secondary("not-now", "Not now", true);
}

/// The way out while this panel's start is pending. It stands where the way
/// back does, away from the Start it replaces, so a second press of Start
/// never cancels it.
pub(super) fn cancel_start_button(
    prep: &Preparation,
    view: &PanelView,
    accessibility: Option<&Frame>,
) -> Option<Button> {
    let action = Action::CancelStart(prep.pending_start.filter(|_| prep.submitting)?);
    let label = text(
        prep.choices.interface_language,
        "Cancel start",
        "Отменить запуск",
    );
    let send = view.send.clone();
    Some(
        page::way_back("cancel-prepared-meeting", label, false)
            .relative()
            .on_click(move |press, _, _| {
                if meant(press) {
                    let _ = send.send(Message::Welcome(action));
                }
            })
            .when_some(accessibility, |button, frame| {
                button.child(frame.welcome_marker(Target::WelcomeCancel, label, action))
            }),
    )
}

/// The Start control. One that has to wait keeps its place, dimmed, and
/// VoiceOver hears why.
pub(super) fn start_button(
    prep: &Preparation,
    view: &PanelView,
    accessibility: Option<&Frame>,
) -> Adaptive {
    let language = prep.choices.interface_language;
    let send = view.send.clone();
    let label = Step::Ready.next(language == MeetingLanguage::Russian);
    let ready = view.can_request_start();
    // Return starts the meeting only through the page's focus handle, so
    // the keycap shows only where that handle exists.
    let keys = prep.setup_focus.is_some().then_some("↩");
    let marker = accessibility.map(|frame| {
        if ready {
            frame.start_marker(label).into_any_element()
        } else {
            let reason = start_status(prep, view).to_owned();
            frame
                .marker(Target::StartPrepared, label.to_owned(), Some(reason))
                .into_any_element()
        }
    });
    page::adaptive(move |room, _| {
        let button = kit::button("start-prepared-meeting", label)
            .shortcut_when(keys.filter(|_| !room.narrow()))
            .disabled(!ready);
        let button = large(button)
            .relative()
            .when(ready, |button| {
                button.on_click(move |press, _, _| {
                    if meant(press) {
                        let _ = send.send(Message::RequestStartPrepared);
                    }
                })
            })
            .children(marker);
        snug(button, label, Fit::Primary)
    })
}

/// Show Settings beside a Start that waits for the Settings window. It
/// brings that window forward in one step; closing Settings brings Start
/// back. The control is bound to the window it was drawn for.
pub(super) fn show_settings_button(
    prep: &Preparation,
    view: &PanelView,
    accessibility: Option<&Frame>,
) -> Option<Adaptive> {
    let control = view.show_settings_control().filter(|_| !prep.submitting)?;
    let label = text(
        prep.choices.interface_language,
        "Show Settings",
        "Показать настройки",
    );
    let send = view.send.clone();
    let button = secondary("show-settings", label, false)
        .relative()
        .on_click(move |_, _, _| {
            let _ = send.send(Message::Settings(control));
        })
        .when_some(accessibility, |button, frame| {
            button.child(frame.choice_marker("freely-show-settings".into(), label.into(), control))
        });
    Some(snug(button, label, Fit::Secondary))
}

/// A recovery a failed start can offer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Recovery {
    Retry,
    TranscriptionOnly,
    OpenNotes,
    AnswerSettings,
    /// Reread the saved settings, as Hide and Show do.
    ReloadSettings,
    /// Open Settings > Diagnostics to save a report.
    Diagnostics,
}

/// A start failure in the user's language: what happened, what to do, and
/// the actions that help. Unknown host text stays in the saved
/// diagnostics; the page says what to do in the user's language.
#[derive(Debug, PartialEq)]
pub(super) struct StartFailure {
    pub(super) title: &'static str,
    pub(super) body: String,
    pub(super) recoveries: &'static [Recovery],
    /// The meeting ran and its process went away.
    pub(super) broke_off: bool,
}

pub(super) fn start_failure(error: &str, language: MeetingLanguage) -> StartFailure {
    use Recovery::*;
    let tr = |english, russian| text(language, english, russian);
    let known = |title: &'static str, body: &'static str, recoveries| StartFailure {
        title,
        body: body.into(),
        recoveries,
        broke_off: false,
    };
    let retry_later = tr(
        "Wait a moment, then choose Start meeting again.",
        "Подождите немного и снова нажмите «Начать встречу».",
    );
    let process = tr("The meeting didn't start", "Встреча не началась");
    let chatgpt = tr("ChatGPT didn't start", "ChatGPT не запустился");
    let chatgpt_body = tr(
        "Start the meeting again, or choose Transcription only.",
        "Начните встречу снова или выберите «Только расшифровка».",
    );
    match error {
        freely_mac_host::protocol::CONNECTION_SETTINGS_UNCONFIRMED => known(
            tr("Confirm the saved connection", "Подтвердите сохранённое подключение"),
            tr(
                "Refresh settings to load the connection again, or choose Transcription only.",
                "Обновите настройки, чтобы загрузить подключение заново, или выберите «Только расшифровка».",
            ),
            &[ReloadSettings, TranscriptionOnly],
        ),
        "Wait for Grok Build settings to finish." => known(
            tr("Grok Build is still saving", "Grok Build ещё сохраняет настройки"),
            retry_later,
            &[Retry],
        ),
        "Shorten the meeting notes or pinned facts."
        | "Сократите заметки или закреплённые факты." => known(
            tr("Meeting notes are too long", "Заметки встречи слишком длинные"),
            tr(
                "Shorten the meeting notes or pinned facts, then start again.",
                "Сократите заметки или закреплённые факты и начните снова.",
            ),
            &[OpenNotes],
        ),
        "The AI connection changed. Hide and reopen Freely to review it or choose transcription only."
        | "Подключение ИИ изменилось. Скройте и снова откройте Freely, чтобы проверить его, или выберите только расшифровку." => known(
            tr("The AI connection changed", "Подключение ИИ изменилось"),
            tr(
                "Refresh settings to review the connection, or choose Transcription only.",
                "Обновите настройки, чтобы проверить подключение, или выберите «Только расшифровка».",
            ),
            &[ReloadSettings, TranscriptionOnly],
        ),
        "Confirm audio sharing for the current speech connection and selected sources." => known(
            tr("Confirm audio sharing", "Подтвердите отправку звука"),
            tr(
                "The speech service or sources changed. Start again to review and approve them.",
                "Сервис расшифровки или источники изменились. Начните снова, чтобы проверить и подтвердить их.",
            ),
            &[Retry],
        ),
        "Freely Desktop settings already have an active writer." => known(
            tr("Settings are busy", "Настройки заняты"),
            tr(
                "Another Freely window is saving settings. Wait a moment, then choose Start meeting again.",
                "Другое окно Freely сохраняет настройки. Подождите и снова нажмите «Начать встречу».",
            ),
            &[Retry],
        ),
        "Local settings could not be read or saved. Check storage access and available disk space." => known(
            tr("Settings couldn't be saved", "Не удалось сохранить настройки"),
            tr(
                "Check that your disk has free space, then choose Start meeting again.",
                "Проверьте свободное место на диске и снова нажмите «Начать встречу».",
            ),
            &[Retry],
        ),
        "Freely could not verify the ChatGPT panel. Reinstall Freely or choose transcription only."
        | "Could not verify the ChatGPT meeting helper. Reinstall Freely from GitHub or choose transcription only." => known(
            tr("ChatGPT couldn't be verified", "Не удалось проверить ChatGPT"),
            tr(
                "Reinstall Freely from GitHub to use your ChatGPT plan, or choose Transcription only.",
                "Переустановите Freely с GitHub, чтобы пользоваться планом ChatGPT, или выберите «Только расшифровка».",
            ),
            &[TranscriptionOnly],
        ),
        "Wait for the previous ChatGPT Plan session to finish." => known(
            tr("ChatGPT is still closing the last meeting", "ChatGPT ещё завершает прошлую встречу"),
            retry_later,
            &[Retry],
        ),
        "Could not start the authenticated ChatGPT Plan session."
        | "Could not launch the ChatGPT Plan owner."
        | "ChatGPT Plan did not become ready in time."
        | "The authenticated ChatGPT Plan owner disconnected." => {
            known(chatgpt, chatgpt_body, &[Retry, TranscriptionOnly])
        }
        "Could not authenticate the installed ChatGPT Plan owner." => known(
            tr("ChatGPT sign-in failed", "Не удалось войти в ChatGPT"),
            tr(
                "Check your ChatGPT plan in Settings, or choose Transcription only.",
                "Проверьте план ChatGPT в настройках или выберите «Только расшифровка».",
            ),
            &[AnswerSettings, TranscriptionOnly],
        ),
        "Sleep interrupted meeting preparation. Start the meeting again." => known(
            tr("The start was interrupted", "Запуск прервался"),
            tr(
                "Your Mac went to sleep while the meeting was starting. Start it again.",
                "Mac ушёл в сон во время запуска встречи. Начните её снова.",
            ),
            &[Retry],
        ),
        "A system event interrupted meeting preparation. Start the meeting again." => known(
            tr("The start was interrupted", "Запуск прервался"),
            tr(
                "macOS interrupted the start, for example by locking the screen. Start the meeting again.",
                "macOS прервала запуск, например при блокировке экрана. Начните встречу снова.",
            ),
            &[Retry],
        ),
        _ if process_failure(error) => known(process, retry_later, &[Retry, Diagnostics]),
        _ => match shortcut_failure(error, language) {
            Some(failure) => failure,
            None => known(
                tr("Couldn't start the meeting", "Не удалось начать встречу"),
                tr(
                    "Try again. If it keeps happening, save diagnostics and attach them to a bug report.",
                    "Повторите попытку. Если ошибка повторяется, сохраните диагностику и приложите её к сообщению об ошибке.",
                ),
                &[Retry, Diagnostics],
            ),
        },
    }
}

/// Process, launch and pipe failures. Their raw system detail stays in
/// the saved diagnostics.
fn process_failure(error: &str) -> bool {
    matches!(
        error,
        "Could not reserve the Freely meeting process."
            | "Could not verify the previous Freely meeting exited."
            | "Freely session is busy"
            | "Freely session exited unexpectedly"
    ) || error.starts_with("Freely session IPC:")
        || error.starts_with("Freely session launch:")
}

/// Errors from Enable extra shortcuts, which the host reports in the same
/// place as a failed start while no meeting runs.
pub(super) fn shortcut_failure(error: &str, language: MeetingLanguage) -> Option<StartFailure> {
    let tr = |english, russian| text(language, english, russian);
    let failure = |title, body| StartFailure {
        title,
        body: String::from(body),
        recoveries: &[],
        broke_off: false,
    };
    Some(match error {
        "For additional global shortcuts, allow Freely in macOS Accessibility and try again." => {
            failure(
                tr(
                    "Extra shortcuts need Accessibility access",
                    "Для дополнительных сочетаний нужен универсальный доступ",
                ),
                tr(
                    "Allow Freely in System Settings › Privacy & Security › Accessibility, then choose Enable extra shortcuts in Settings again.",
                    "Разрешите Freely в Системных настройках › Конфиденциальность и безопасность › Универсальный доступ, затем снова включите дополнительные сочетания в настройках Freely.",
                ),
            )
        }
        "Keep recovery shortcuts enabled until Freely is shown again" => failure(
            tr("Shortcuts stay on for now", "Сочетания пока остаются включены"),
            tr(
                "Freely keeps its recovery shortcuts while it is hidden. Show Freely, then try again.",
                "Пока Freely скрыт, его сочетания для возврата остаются включены. Покажите Freely и повторите попытку.",
            ),
        ),
        "End display sharing before requesting hotkey access" => failure(
            tr("End display sharing first", "Сначала завершите показ экрана"),
            tr(
                "Freely asks for shortcut access only when no display is shared. End sharing, then try again.",
                "Freely запрашивает доступ к сочетаниям, только когда экран не показывается. Завершите показ и повторите попытку.",
            ),
        ),
        _ if error.starts_with("Freely hotkey preference:") => failure(
            tr("Shortcuts couldn't be saved", "Не удалось сохранить сочетания"),
            tr(
                "Check that your disk has free space, then try again.",
                "Проверьте свободное место на диске и повторите попытку.",
            ),
        ),
        _ => return None,
    })
}

/// The failure the page explains. After a meeting ran, its own errors
/// belong to that meeting and are not called a failed start. Only how the
/// meeting ended is worth a word: a crash, a provider Freely could not
/// confirm had stopped, or a slow cleanup.
pub(super) fn shown_failure(
    error: &str,
    language: MeetingLanguage,
    meeting_ran: bool,
) -> Option<StartFailure> {
    if let Some(failure) = shortcut_failure(error, language) {
        return Some(failure);
    }
    if !meeting_ran {
        return Some(start_failure(error, language));
    }
    ended_failure(error, language)
}

/// How the meeting ended, when the host reports a problem with it. The host
/// puts a slow cleanup on its own line before the error the meeting ended
/// with, so each line is read on its own.
fn ended_failure(error: &str, language: MeetingLanguage) -> Option<StartFailure> {
    let tr = |english, russian| text(language, english, russian);
    let ended = |title, body: &'static str| StartFailure {
        title,
        body: body.into(),
        recoveries: &[Recovery::Diagnostics],
        broke_off: false,
    };
    let lines = || error.lines().map(str::trim);
    if lines().any(|line| line == "Could not confirm that ChatGPT Plan stopped sending requests.") {
        return Some(ended(
            tr(
                "Couldn't confirm that ChatGPT stopped",
                "Не удалось подтвердить остановку ChatGPT",
            ),
            tr(
                "Freely ended the meeting but couldn't confirm that your ChatGPT plan stopped sending requests. If it keeps happening, save diagnostics.",
                "Freely завершил встречу, но не смог подтвердить, что план ChatGPT перестал отправлять запросы. Если это повторяется, сохраните диагностику.",
            ),
        ));
    }
    if lines().any(|line| line == freely_mac_host::protocol::GROK_RETIREMENT_UNCONFIRMED) {
        return Some(ended(
            tr(
                "Couldn't confirm that Grok Build stopped",
                "Не удалось подтвердить остановку Grok Build",
            ),
            tr(
                "Freely ended the meeting but couldn't confirm that Grok Build stopped working on it. If it keeps happening, save diagnostics.",
                "Freely завершил встречу, но не смог подтвердить, что Grok Build прекратил работу над ней. Если это повторяется, сохраните диагностику.",
            ),
        ));
    }
    if lines().any(process_failure) {
        return Some(StartFailure {
            broke_off: true,
            ..ended(
                tr("The meeting stopped unexpectedly", "Встреча прервалась"),
                tr(
                    "Freely's meeting process closed. Start a new meeting when you're ready. If it keeps happening, save diagnostics.",
                    "Процесс встречи Freely закрылся. Начните новую встречу, когда будете готовы. Если это повторяется, сохраните диагностику.",
                ),
            )
        });
    }
    lines()
        .any(|line| {
            matches!(
                line,
                "Meeting cleanup exceeded two seconds."
                    | "Завершение встречи заняло больше двух секунд."
            )
        })
        .then(|| {
            ended(
                tr("The meeting was slow to close", "Встреча долго завершалась"),
                tr(
                    "Freely ended the meeting, but closing it took more than two seconds. If it keeps happening, save diagnostics.",
                    "Freely завершил встречу, но это заняло больше двух секунд. Если это повторяется, сохраните диагностику.",
                ),
            )
        })
}

/// The problem the page opens with, unless the person closed it: a start
/// that failed, or how the last meeting ended.
pub(super) fn page_failure(prep: &Preparation, view: &PanelView) -> Option<StartFailure> {
    let error = view
        .session
        .error
        .as_deref()
        .filter(|error| !prep.submitting && !prep.has_put_away(error))?;
    let language = prep.choices.interface_language;
    let mut failure = shown_failure(error, language, prep.meeting_ran)?;
    if let Some(kept) = view.kept_words_told(language).filter(|_| failure.broke_off) {
        failure.body = kept;
    }
    Some(failure)
}

impl StartFailure {
    /// What went wrong as the page's headline, with a way to put it away.
    pub(super) fn headline(&self, list: &ChoiceList<'_>) -> Headline {
        let language = list.prep.choices.interface_language;
        let marker = list.accessibility.map(|frame| {
            frame.marker(
                Target::MeetingError,
                self.title.to_owned(),
                Some(page::joined(self.title, &self.body)),
            )
        });
        page::headline(self.title)
            .trouble()
            .marker(marker)
            .end(list.dismiss(
                "start-failure-dismiss",
                text(language, "Dismiss", "Закрыть"),
                Choice::DismissStartError,
            ))
    }

    /// What to do about it, with the actions that help. Each is a guarded
    /// setup choice, so a delayed press cannot act on a newer state. Trying
    /// again needs no button of its own: Start meeting does exactly that.
    pub(super) fn body(&self, list: &ChoiceList<'_>, view: &PanelView) -> Div {
        let prep = list.prep;
        let language = prep.choices.interface_language;
        let tr = |english, russian| text(language, english, russian);
        let recover = |recovery: Recovery, id, label, glyph| {
            list.action(id, label, Role::Secondary, glyph, Choice::Recover(recovery))
        };
        let actions: Vec<Button> = self
            .recoveries
            .iter()
            .filter_map(|recovery| match recovery {
                Recovery::Retry => None,
                Recovery::TranscriptionOnly => (!prep.transcription_only).then(|| {
                    recover(
                        *recovery,
                        "start-transcription-only",
                        tr("Transcription only", "Только расшифровка"),
                        None,
                    )
                }),
                Recovery::OpenNotes => (!prep.transcription_only).then(|| {
                    recover(
                        *recovery,
                        "start-open-notes",
                        tr("Edit meeting notes", "Изменить заметки"),
                        Some(Icon::Document),
                    )
                }),
                Recovery::ReloadSettings => {
                    view.reload_button("start-failure", language, list.accessibility)
                }
                Recovery::AnswerSettings => Some(recover(
                    *recovery,
                    "start-open-settings",
                    tr("Open Settings", "Открыть настройки"),
                    Some(Icon::Settings),
                )),
                Recovery::Diagnostics => Some(recover(
                    *recovery,
                    "start-save-diagnostics",
                    tr("Save diagnostics…", "Сохранить диагностику…"),
                    None,
                )),
            })
            .collect();
        // What is left of a meeting that broke off comes first.
        let copy = self
            .broke_off
            .then(|| view.copy_kept_button(language, list.accessibility))
            .flatten();
        let actions: Vec<Button> = copy.into_iter().chain(actions).collect();
        div()
            .flex()
            .flex_col()
            .gap(px(space::M))
            .pb(px(space::L))
            .child(page::sentence(self.body.clone()))
            .when(!actions.is_empty(), |body| {
                body.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(space::M))
                        .children(actions.into_iter().map(page::whole)),
                )
            })
    }
}
