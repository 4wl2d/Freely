use super::accessibility::{
    readable_answer_text, Choice as AccessibilityChoice, Frame as AccessibilityFrame,
    Target as AccessibilityTarget,
};
use super::answer_setup::{
    AnswerSetup, AnswerSource, CustomAuthChoice, Probe, PAGE_SIZE, PROFILES,
};
use super::audio_choices::Action as AudioChoice;
use super::backdrop::{Backdrop, OPACITIES};
use super::chatgpt_settings;
use super::context_settings;
use super::contrast::Palette;
use super::diagnostics;
use super::display_share_owner::{DisplayShareOwner, PrivacyNotice};
use super::grok_build_settings;
use super::hotkey::{self, HintShortcutEditor, HintShortcutIssue};
use super::meeting_context::{self, MeetingContextDraft};
use super::presentation::{self, can_present, completed_answer};
use super::screen_context;
use super::settings_window::{Section, SettingsWindow};
use super::speech_setup::{exact_locale, SpeechConsent, SpeechSetup};
use super::{
    can_choose_whisper_language, model_bytes, AnswerLanguageOwner, Desktop, LiveMeeting,
    ModelState, SetupWindow, SourceAction, SourceChooser, UpdateCheck, WhisperLanguageSelection,
};
use freely_app::{AnswerRetry, AudioInputLevel, QuickAction, SessionStatusSlice};
use freely_core::{AnswerLifecycle, AudioSource, SessionPhase, SourceStatus, TranscriptFinality};
use freely_desktop::answer_actions::AnswerAction;
use freely_desktop::cloud_speech::{chunked_speech_details, ChunkedSpeechDetails};
use freely_desktop::local_speech::{whisper_models, WhisperModel, WHISPER_ENGINE_LINKED};
use freely_desktop::meeting_export::{panel_entries, Entry};
use freely_desktop::scene_trace::{self, TextScene};
use freely_desktop::updates::{UpdateStatus, RELEASES_URL};
use freely_storage::{
    ApiAnswerProvider, CloudSpeechProvider, CloudSpeechRegion, CloudSpeechSettings,
    CompatibleSpeechAuthentication, DesktopLocalSpeechModel, InterfaceLanguage, SystemAudioScope,
};
use gpui::{
    div, prelude::*, rgb, Context, Div, ElementId, FontWeight, KeyDownEvent, SharedString,
    Stateful, Window, WindowAppearance,
};

#[derive(Clone, Copy)]
pub(super) struct Style {
    language: InterfaceLanguage,
    contrast: Option<Palette>,
    canvas: u32,
    surface: u32,
    ink: u32,
    muted: u32,
    outline: u32,
    accent: u32,
}

impl Style {
    pub(super) fn action_colors(self) -> freely_desktop::action_menu::Colors {
        freely_desktop::action_menu::Colors {
            panel: self.surface,
            ink: self.ink,
            muted: self.muted,
            accent: self.accent,
        }
    }

    fn actions_button(self, cx: &Context<SetupWindow>) -> Stateful<Div> {
        self.window_control(
            cx,
            "open-actions",
            self.t("Actions · Ctrl+K", "Действия · Ctrl+K"),
            false,
            SetupWindow::toggle_actions,
        )
    }

    pub(super) fn russian(self) -> bool {
        self.language == InterfaceLanguage::Russian
    }

    fn new(window: &Window, language: InterfaceLanguage, cx: &Context<SetupWindow>) -> Self {
        let contrast = Palette::current(cx);
        let (canvas, surface, ink, muted, outline, accent) = match (contrast, window.appearance()) {
            (Some(colors), _) => (
                colors.background,
                colors.background,
                colors.text,
                colors.text,
                colors.text,
                colors.text,
            ),
            (None, WindowAppearance::Dark | WindowAppearance::VibrantDark) => {
                (0x181a1e, 0x22252b, 0xf0f3f8, 0xb6bfcc, 0x383e48, 0x91bdff)
            }
            _ => (0xf4f6fa, 0xffffff, 0x171e2b, 0x4b576b, 0xd5dde9, 0x1a55a9),
        };
        Self {
            language,
            contrast,
            canvas,
            surface,
            ink,
            muted,
            outline,
            accent,
        }
    }

    pub(super) fn t(self, english: &'static str, russian: &'static str) -> &'static str {
        match self.language {
            InterfaceLanguage::English => english,
            InterfaceLanguage::Russian => russian,
        }
    }

    pub(super) fn muted(self, text: impl Into<SharedString>) -> Div {
        div()
            .text_sm()
            .text_color(rgb(self.muted))
            .child(text.into())
    }

    fn window_feedback(
        self,
        text: impl Into<String>,
        accessibility: Option<&AccessibilityFrame>,
    ) -> Div {
        let text = text.into();
        self.muted(text.clone())
            .when_some(accessibility, |status, frame| {
                status.relative().child(frame.marker(
                    AccessibilityTarget::WindowFeedback,
                    text,
                    None,
                ))
            })
    }

    pub(super) fn box_(self) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_2()
            .rounded_lg()
            .border_1()
            .border_color(rgb(self.outline))
            .bg(rgb(self.surface))
            .p_4()
    }

    pub(super) fn control(
        self,
        cx: &Context<SetupWindow>,
        id: impl Into<ElementId>,
        text: impl Into<SharedString>,
        emphasis: bool,
        apply: impl Fn(&mut SetupWindow, &mut Context<SetupWindow>) + 'static,
    ) -> Stateful<Div> {
        self.window_control(cx, id, text, emphasis, move |view, _, cx| apply(view, cx))
    }

    pub(super) fn choice_control(
        self,
        cx: &Context<SetupWindow>,
        frame: Option<&AccessibilityFrame>,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        emphasis: bool,
        action: AccessibilityChoice,
    ) -> Stateful<Div> {
        let label = label.into();
        let painted = action.clone();
        self.window_control(cx, id, label.clone(), emphasis, move |view, window, cx| {
            action.clone().invoke(view, window, cx);
        })
        .when_some(frame, |button, frame| {
            button
                .relative()
                .child(frame.choice_marker(label.to_string(), Some(painted)))
        })
    }

    pub(super) fn choice_label(
        self,
        frame: Option<&AccessibilityFrame>,
        label: impl Into<String>,
    ) -> Div {
        let label = label.into();
        self.muted(label.clone()).when_some(frame, |row, frame| {
            row.relative().child(frame.choice_marker(label, None))
        })
    }

    pub(super) fn setup_control(
        self,
        cx: &Context<SetupWindow>,
        frame: Option<&AccessibilityFrame>,
        target: AccessibilityTarget,
        id: impl Into<ElementId>,
        label: &str,
        emphasis: bool,
    ) -> Stateful<Div> {
        self.window_control(
            cx,
            id,
            label.to_owned(),
            emphasis,
            move |view, window, cx| super::accessibility::invoke_setup(target, view, window, cx),
        )
        .when_some(frame, |button, frame| {
            button
                .relative()
                .child(frame.marker(target, label.to_owned(), None))
        })
    }

    fn meeting_panel_button(
        self,
        cx: &Context<SetupWindow>,
        frame: Option<&AccessibilityFrame>,
        target: AccessibilityTarget,
        id: &'static str,
        label: &'static str,
        emphasis: bool,
    ) -> Stateful<Div> {
        self.window_control(cx, id, label, emphasis, move |view, window, cx| {
            view.invoke_meeting_panel_button(target, window, cx);
        })
        .when_some(frame, |button, frame| {
            button
                .relative()
                .child(frame.marker(target, label.into(), None))
        })
    }

    fn model_status(self, frame: Option<&AccessibilityFrame>, label: impl Into<String>) -> Div {
        let label = label.into();
        self.muted(label.clone()).when_some(frame, |row, frame| {
            row.relative()
                .child(frame.marker(AccessibilityTarget::ModelStatus, label, None))
        })
    }

    pub(super) fn window_control(
        self,
        cx: &Context<SetupWindow>,
        id: impl Into<ElementId>,
        text: impl Into<SharedString>,
        emphasis: bool,
        apply: impl Fn(&mut SetupWindow, &mut Window, &mut Context<SetupWindow>) + 'static,
    ) -> Stateful<Div> {
        div()
            .id(id)
            .tab_index(0)
            .cursor_pointer()
            .rounded_md()
            .px_2()
            .py_1()
            .border_1()
            .border_color(rgb(if emphasis { self.accent } else { self.outline }))
            .text_color(rgb(if emphasis { self.accent } else { self.ink }))
            .hover(move |style| match self.contrast {
                Some(colors) => style
                    .bg(rgb(colors.highlight))
                    .text_color(rgb(colors.highlight_text)),
                None => style.bg(rgb(self.canvas)),
            })
            .focus(move |style| match self.contrast {
                Some(colors) => style
                    .border_2()
                    .bg(rgb(colors.highlight))
                    .text_color(rgb(colors.highlight_text)),
                None => style.border_color(rgb(self.accent)).bg(rgb(self.canvas)),
            })
            .child(text.into())
            // GPUI invokes the focused element's click handler on Enter or Space.
            .on_click(cx.listener(move |this, _, window, cx| {
                if this.actions.is_none() && this.settings_accepts_control(window) {
                    apply(this, window, cx);
                }
            }))
    }

    fn source_name(self, source: AudioSource) -> &'static str {
        match source {
            AudioSource::LocalUser => self.t("Microphone", "Микрофон"),
            AudioSource::SystemAudio => self.t("Computer audio", "Звук компьютера"),
        }
    }

    fn source_status(self, status: Option<&SourceStatus>) -> &'static str {
        match status {
            Some(SourceStatus::Preparing) => self.t("Starting…", "Подключается…"),
            Some(SourceStatus::Running) => self.t("Listening", "Слушаю"),
            Some(SourceStatus::Paused) => self.t("Paused", "Пауза"),
            Some(SourceStatus::Failed(_)) => self.t("Unavailable", "Недоступен"),
            _ => self.t("Off", "Выкл."),
        }
    }

    fn source_activity(
        self,
        status: &SessionStatusSlice,
        source: AudioSource,
    ) -> (&'static str, Option<&'static str>) {
        let lifecycle_status = status.sources.get(&source);
        let level = status
            .input_levels
            .get(&source)
            .filter(|_| lifecycle_status == Some(&SourceStatus::Running));
        match level {
            Some(AudioInputLevel::Waiting) => (self.t("Awaiting audio", "Ждём звук"), None),
            Some(AudioInputLevel::NoAudio) => {
                let action = match source {
                    AudioSource::LocalUser => self.t(
                        "Check that the microphone is unmuted.",
                        "Проверьте, включён ли микрофон.",
                    ),
                    AudioSource::SystemAudio => self.t(
                        "Play sound in the meeting app.",
                        "Включите звук в приложении встречи.",
                    ),
                };
                (self.t("No audio", "Нет звука"), Some(action))
            }
            Some(AudioInputLevel::Quiet) => {
                let action = match source {
                    AudioSource::LocalUser => self.t(
                        "Move closer or raise the microphone level.",
                        "Подойдите ближе или увеличьте уровень микрофона.",
                    ),
                    AudioSource::SystemAudio => self.t(
                        "Raise playback volume in the meeting app.",
                        "Увеличьте громкость в приложении встречи.",
                    ),
                };
                (self.t("Quiet", "Тихо"), Some(action))
            }
            Some(AudioInputLevel::Low) => (self.t("Low level", "Низкий уровень"), None),
            Some(AudioInputLevel::Medium) => (self.t("Medium level", "Средний уровень"), None),
            Some(AudioInputLevel::High) => (self.t("High level", "Высокий уровень"), None),
            None => (self.source_status(lifecycle_status), None),
        }
    }

    fn speech_region(self, region: CloudSpeechRegion) -> &'static str {
        match region {
            CloudSpeechRegion::Global => self.t("Global", "Весь мир"),
            CloudSpeechRegion::UnitedStates => self.t("United States", "США"),
            CloudSpeechRegion::EuropeanUnion => self.t("European Union", "Европейский союз"),
            CloudSpeechRegion::India => self.t("India", "Индия"),
            CloudSpeechRegion::Singapore => self.t("Singapore", "Сингапур"),
            CloudSpeechRegion::AwsTranscribe(region) => region.code(),
            CloudSpeechRegion::GoogleCloudSpeech(region) => region.code(),
            CloudSpeechRegion::AzureSpeech(region) => region.code(),
            CloudSpeechRegion::YandexSpeechKit(region) => region.code(),
            CloudSpeechRegion::CustomEndpoint => self.t("Configured server", "Настроенный сервер"),
        }
    }

    fn meeting_phase(self, status: &SessionStatusSlice) -> &'static str {
        match status.phase {
            SessionPhase::Preparing => self.t("Starting audio…", "Подключаем звук…"),
            SessionPhase::Running
                if status.sources.values().any(|s| *s == SourceStatus::Running) =>
            {
                self.t("Listening", "Слушаю")
            }
            SessionPhase::Recovering => self.t("Reconnecting audio…", "Восстанавливаем звук…"),
            SessionPhase::Paused => self.t("Paused", "Пауза"),
            SessionPhase::Stopping => self.t("Ending…", "Завершаем…"),
            _ => self.t("No active sources", "Нет активных источников"),
        }
    }
}

impl Render for SetupWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        super::text_scale::apply(window, cx);
        let welcome_language = self.welcome_language();
        let language = welcome_language.unwrap_or_else(|| {
            self.desktop
                .as_ref()
                .map_or(InterfaceLanguage::English, |d| {
                    d.settings.interface_language
                })
        });
        let style = Style::new(window, language, cx);
        if self.primary_window(window) {
            self.prepare_actions(window, cx);
        }
        let accessibility = self.accessibility_frame(window, cx);
        if !self.primary_window(window) {
            return self
                .settings_for_window(window)
                .map_or_else(div, |settings| {
                    render_settings_window(self, settings, accessibility.as_ref(), style, cx)
                });
        }
        let action_frame = accessibility.as_ref().filter(|_| self.actions.is_some());
        let accessibility = accessibility.as_ref().filter(|_| self.actions.is_none());
        let live = self
            .desktop
            .as_ref()
            .and_then(|desktop| desktop.meeting.as_ref());
        let compact = live.is_some_and(LiveMeeting::is_compact);
        let confirming_end = live.is_some_and(|live| live.confirm_end);

        let hidden = self.display_ui_hidden();
        let backdrop = Backdrop::new(
            style.canvas,
            self.desktop
                .as_ref()
                .map_or(1.0, |desktop| desktop.settings.preferences.overlay.opacity),
            self.translucent_backdrop && style.contrast.is_none() && !hidden,
        );
        let confirmation = self.display_share.as_ref().filter(|owner| owner.confirming);
        let screen = match (hidden, confirmation, self.desktop.as_ref(), live) {
            (true, _, _, _) => div(),
            (_, _, _, _) if self.settings_window.is_some() => style.box_().child(style.t(
                "Close Freely Settings to continue meeting preparation.",
                "Закройте настройки Freely, чтобы продолжить подготовку к встрече.",
            )),
            (_, Some(owner), _, _) => {
                render_display_share_confirmation(owner, accessibility, style, cx)
            }
            (_, _, _, Some(live)) if compact => {
                render_compact_meeting(live, accessibility, style, cx)
            }
            (_, _, Some(desktop), _) if welcome_language.is_some() => {
                render_welcome(desktop, accessibility, style, cx)
            }
            (_, _, Some(desktop), _) => render_desktop(desktop, self, accessibility, style, cx),
            _ => div()
                .child(
                    div()
                        .text_xl()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Prepare a meeting"),
                )
                .child(style.muted("Speech is local by default. Capture is off.")),
        };
        let privacy_action = self.primary_privacy_control_visible();
        let privacy_control = self
            .display_share
            .as_ref()
            .filter(|_| privacy_action)
            .map(|owner| {
                div()
                    .child(style.setup_control(
                        cx,
                        accessibility,
                        AccessibilityTarget::PrepareDisplayPrivacy,
                        "display-privacy-confirm",
                        style.t(
                            "Hide Freely for full-display sharing",
                            "Скрыть Freely для показа всего экрана",
                        ),
                        false,
                    ))
                    .when_some(owner.notice, |control, notice| {
                        control.child(style.muted(display_privacy_notice(style, notice)))
                    })
            });
        let (above_screen, below_screen) = if welcome_language.is_some() {
            (None, privacy_control.map(|control| control.mt_4()))
        } else {
            (privacy_control.map(|control| control.mb_3()), None)
        };

        div()
            .relative()
            .size_full()
            .bg(backdrop.fill)
            .track_focus(&self.action_focus)
            .capture_key_down(cx.listener(Self::actions_key_down))
            .capture_key_up(cx.listener(Self::actions_key_up))
            .on_key_down(cx.listener(Self::panel_navigation))
            .when(backdrop.inset_content, |root| root.p_2())
            .text_color(rgb(style.ink))
            .child(
                div()
                    .id(if compact {
                        "meeting-bar"
                    } else if confirming_end {
                        "end-confirmation"
                    } else if self.speech_consent.is_some() {
                        "cloud-speech-consent"
                    } else if self.speech_setup.is_some() {
                        "cloud-speech-setup"
                    } else if welcome_language.is_some() {
                        "welcome"
                    } else {
                        "meeting-panel"
                    })
                    .tab_group()
                    .size_full()
                    .when(backdrop.inset_content, |panel| panel.bg(rgb(style.canvas)))
                    .overflow_y_scroll()
                    .when(compact, |panel| panel.px_3().py_2())
                    .when(!compact, |panel| panel.p_6())
                    .when_some(
                        live.filter(|_| {
                            !compact && !confirming_end && self.hint_shortcut_editor.is_none()
                        }),
                        |panel, live| panel.track_scroll(&live.panel_scroll),
                    )
                    .children(above_screen)
                    .child(screen)
                    .children(below_screen),
            )
            .children(self.render_actions(window, action_frame, style, cx))
            .when_some(accessibility.or(action_frame), |root, frame| {
                root.child(frame.flush_marker())
            })
            .when_some(self.smoke_color, |root, color| {
                root.child(
                    div()
                        .absolute()
                        .bottom_0()
                        .left_0()
                        .right_0()
                        .h_10()
                        .bg(rgb(color)),
                )
            })
    }
}

impl SetupWindow {
    fn panel_navigation(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.actions.is_some()
            || self.display_ui_hidden()
            || self.native_dialog_open()
            || !self.settings_accepts_control(window)
        {
            return;
        }
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        if mods.alt || mods.platform {
            return;
        }
        if key == "tab" && !mods.control {
            if mods.shift {
                window.focus_prev();
            } else {
                window.focus_next();
            }
        } else if !mods.shift
            && ((!mods.control && key == "escape") || (mods.control && matches!(key, "[" | "х")))
        {
            if !event.is_held {
                self.back_from_panel(window, cx);
            }
        } else {
            return;
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    fn back_from_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let live = self
            .desktop
            .as_ref()
            .and_then(|desktop| desktop.meeting.as_ref());
        if self
            .display_share
            .as_ref()
            .is_some_and(|owner| owner.confirming)
        {
            self.cancel_display_privacy(cx);
        } else if live.is_some_and(|meeting| meeting.confirm_end) {
            self.continue_meeting(window, cx);
        } else if self.hint_shortcut_editor.is_some() {
            self.close_hint_shortcuts(cx);
        } else if self.speech_consent.is_some() {
            self.cancel_speech_consent(cx);
        } else if self.pending_plan_start.is_some() {
            self.cancel_pending_plan_start(cx);
            cx.notify();
        } else if let Some(editor) = &self.speech_setup {
            if editor.chunked_review.is_some() {
                self.cancel_chunked_test(cx);
            } else {
                self.close_speech_setup(cx);
            }
        } else if self.chatgpt_settings.is_some() {
            self.close_chatgpt_settings(cx);
        } else if self.grok_build_settings.is_some() {
            self.close_grok_build_settings(cx);
        } else if self.answer_setup.is_some() {
            self.close_answers(cx);
        } else if let Some(context) = &self.context_settings {
            if context.confirming_delete() {
                self.profile_action(freely_desktop::profiles::Action::CancelDelete, window, cx);
            } else {
                self.close_context_settings(cx);
            }
        } else if let Some(meeting) = live {
            if meeting.screen_control.blocks_questions() {
                self.close_screen_context(window, cx);
            } else if meeting.presentation.picker.is_some() {
                self.close_presentation_picker(cx);
            } else if meeting.transcript_selection.is_some() {
                self.jump_to_latest(cx);
            } else if meeting.expanded {
                self.collapse_meeting(window, cx);
            }
        } else if self
            .settings_for_window(window)
            .is_some_and(|settings| settings.section != Section::Audio)
        {
            self.close_settings(cx);
        } else if let Some(chooser) = self.desktop.as_ref().and_then(|desktop| desktop.chooser) {
            self.toggle_chooser(chooser, cx);
        } else if self.local_model_options_open {
            self.local_model_options_open = false;
            cx.notify();
        } else if !self.primary_window(window) {
            self.close_settings(cx);
        }
    }
}

fn render_settings_window(
    view: &SetupWindow,
    settings: &SettingsWindow,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let Some(desktop) = view
        .desktop
        .as_ref()
        .filter(|desk| desk.meeting.is_none() && !desk.stopping)
    else {
        return div();
    };
    if view.display_ui_hidden() {
        return div();
    }
    let sections = [
        (
            Section::Audio,
            AccessibilityTarget::SettingsAudio,
            "settings-audio",
            style.t("Audio and speech", "Звук и речь"),
        ),
        (
            Section::Answers,
            AccessibilityTarget::SettingsAnswers,
            "settings-answers",
            style.t("Answer models", "Модели ответов"),
        ),
        (
            Section::Context,
            AccessibilityTarget::SettingsContext,
            "settings-context",
            style.t("Context and instructions", "Контекст и инструкции"),
        ),
        (
            Section::Interface,
            AccessibilityTarget::SettingsInterface,
            "settings-interface",
            style.t("Interface and shortcuts", "Интерфейс и клавиши"),
        ),
        (
            Section::Privacy,
            AccessibilityTarget::SettingsPrivacy,
            "settings-privacy",
            style.t("Privacy", "Приватность"),
        ),
        (
            Section::Diagnostics,
            AccessibilityTarget::SettingsDiagnostics,
            "settings-diagnostics",
            style.t("Diagnostics", "Диагностика"),
        ),
    ];
    let confirmation = view.display_share.as_ref().filter(|owner| owner.confirming);
    let content = if let Some(owner) = confirmation {
        render_display_share_confirmation(owner, accessibility, style, cx)
    } else if let Some(editor) = &view.context_settings {
        context_settings::render_settings(editor, style, accessibility, cx)
    } else if let Some(editor) = &view.hint_shortcut_editor {
        render_hint_shortcut_editor(
            desktop,
            editor,
            view.translucent_backdrop,
            accessibility,
            style,
            cx,
        )
    } else if let Some(editor) = &view.speech_setup {
        render_speech_setup(desktop, editor, true, style, cx)
    } else if let Some(editor) = &view.chatgpt_settings {
        chatgpt_settings::render(editor, style, cx)
    } else if let Some(editor) = &view.grok_build_settings {
        grok_build_settings::render(desktop, editor, style, cx)
    } else if let Some(editor) = &view.answer_setup {
        render_answer_setup(desktop, editor, accessibility, true, style, cx)
    } else {
        match settings.section {
            Section::Audio => div()
                .flex()
                .flex_col()
                .gap_3()
                .child(render_sources(desktop, accessibility, style, cx))
                .when(
                    desktop.settings.cloud_speech.is_none()
                        || matches!(desktop.local_model.state, ModelState::Downloading),
                    |body| {
                        body.child(render_model(
                            desktop,
                            view.local_model_options_open,
                            false,
                            accessibility,
                            style,
                            cx,
                        ))
                    },
                )
                .when(can_choose_whisper_language(&desktop.settings), |body| {
                    body.child(render_whisper_language(
                        &desktop.settings.preferences.audio.speech_language,
                        None,
                        accessibility,
                        style,
                        cx,
                    ))
                })
                .child(render_speech_preferences(desktop, accessibility, style, cx)),
            Section::Answers => div()
                .flex()
                .flex_col()
                .gap_3()
                .child(render_answer_preferences(desktop, accessibility, style, cx))
                .child(super::answer_options::render(
                    desktop,
                    accessibility,
                    style,
                    cx,
                ))
                .when_some(view.settings_answer_language(settings), |body, saved| {
                    body.child(style.box_().child(render_answer_language(
                        AnswerLanguageOwner::Settings(settings.handle.window_id()),
                        saved,
                        accessibility,
                        style,
                        cx,
                    )))
                }),
            Section::Context => style
                .box_()
                .when(
                    desktop.settings.preferences.selected_profile_id.is_some()
                        && desktop
                            .settings
                            .preferences
                            .selected_meeting_preset()
                            .is_none(),
                    |pane| {
                        pane.child(style.muted(style.t(
                            "A custom profile is selected for the next meeting.",
                            "Для следующей встречи выбран свой профиль.",
                        )))
                    },
                )
                .child(style.control(
                    cx,
                    "edit-context",
                    style.t(
                        "Edit meeting presets and instructions",
                        "Изменить сценарии встреч и инструкции",
                    ),
                    false,
                    SetupWindow::open_context_settings,
                ))
                .child(style.setup_control(
                    cx,
                    accessibility,
                    AccessibilityTarget::ProfilesOpen,
                    "custom-profiles",
                    style.t("Custom profiles", "Свои профили"),
                    false,
                )),
            Section::Interface => style
                .box_()
                .child(style.setup_control(
                    cx,
                    accessibility,
                    AccessibilityTarget::Language,
                    "settings-language",
                    match style.language {
                        InterfaceLanguage::English => "Русский",
                        InterfaceLanguage::Russian => "English",
                    },
                    false,
                ))
                .child(style.setup_control(
                    cx,
                    accessibility,
                    AccessibilityTarget::OpenShortcuts,
                    "settings-hint-shortcut",
                    &configured_hint_label(desktop, style),
                    false,
                ))
                .child(render_backdrop_controls(
                    view.translucent_backdrop,
                    desktop.settings.preferences.overlay.opacity,
                    accessibility,
                    style,
                    cx,
                )),
            Section::Privacy => style
                .box_()
                .child(style.setup_control(
                    cx,
                    accessibility,
                    AccessibilityTarget::PrepareDisplayPrivacy,
                    "settings-display-privacy",
                    style.t(
                        "Hide Freely for full-display sharing",
                        "Скрыть Freely при демонстрации всего экрана",
                    ),
                    false,
                ))
                .when_some(
                    view.display_share.as_ref().and_then(|owner| owner.notice),
                    |body, notice| body.child(style.muted(display_privacy_notice(style, notice))),
                ),
            Section::Diagnostics => div()
                .flex()
                .flex_col()
                .gap_3()
                .child(diagnostics::render(view, accessibility, style, cx))
                .child(render_updates(&desktop.update_check, style, cx)),
        }
    };
    div()
        .relative()
        .size_full()
        .bg(rgb(style.canvas))
        .text_color(rgb(style.ink))
        .child(
            div()
                .id("freely-settings")
                .track_focus(&settings.focus)
                .tab_group()
                .size_full()
                .overflow_y_scroll()
                .p_6()
                .flex()
                .flex_col()
                .gap_4()
                .on_key_down(cx.listener(SetupWindow::panel_navigation))
                .child(
                    div()
                        .flex()
                        .justify_between()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_xl()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(style.t("Freely Settings", "Настройки Freely")),
                        )
                        .when(!view.native_dialog_open(), |header| {
                            header.child(style.setup_control(
                                cx,
                                accessibility,
                                AccessibilityTarget::CloseSettings,
                                "settings-close",
                                style.t("Close", "Закрыть"),
                                false,
                            ))
                        }),
                )
                .when(
                    confirmation.is_none() && view.settings_chrome_visible(),
                    |body| {
                        body.child(div().flex().flex_wrap().gap_2().children(
                            sections.into_iter().map(|(section, action, id, title)| {
                                style.setup_control(
                                    cx,
                                    accessibility,
                                    action,
                                    id,
                                    title,
                                    section == settings.section,
                                )
                            }),
                        ))
                    },
                )
                .child(content)
                .when_some(desktop.error.as_ref(), |body, error| {
                    let accessibility =
                        accessibility.filter(|_| view.settings_answer_language(settings).is_some());
                    body.child(style.window_feedback(error.clone(), accessibility))
                }),
        )
        .when_some(accessibility, |root, frame| {
            root.child(frame.flush_marker())
        })
}

fn display_privacy_notice(style: Style, notice: PrivacyNotice) -> &'static str {
    match notice {
        PrivacyNotice::NativeDialogOpen => style.t(
            "Close the source picker or save dialog before hiding Freely.",
            "Закройте окно выбора источника или сохранения перед скрытием Freely.",
        ),
        PrivacyNotice::NativeUnavailable => style.t(
            "Windows could not verify that Freely can stay hidden.",
            "Windows не подтвердила, что Freely может оставаться скрытым.",
        ),
        PrivacyNotice::StorageUnavailable => style.t(
            "Freely could not save the display sharing lock.",
            "Не удалось сохранить блокировку показа экрана.",
        ),
    }
}

fn render_display_share_confirmation(
    owner: &DisplayShareOwner,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let title = style.t(
        "Hide Freely for full-display sharing?",
        "Скрыть Freely для показа всего экрана?",
    );
    let behaviour = style.t(
        "Freely closes its Presentation and Settings windows and hides the panel. If a meeting is running, audio capture continues.",
        "Freely закроет окна Presentation и настроек и скроет панель. Если идёт встреча, захват звука продолжится.",
    );
    let shortcuts = style.t(
        "After sharing ends, press Ctrl+Alt+Shift+F8 to unlock, then Ctrl+Alt+Shift+F9 to show Freely.",
        "После показа нажмите Ctrl+Alt+Shift+F8 для разблокировки, затем Ctrl+Alt+Shift+F9 для открытия Freely.",
    );
    let menu = style.t(
        "You can also use Freely End Display Sharing and then Freely Show in the Start menu.",
        "Также можно выбрать «Freely End Display Sharing», затем «Freely Show» в меню «Пуск».",
    );
    let notice = owner
        .notice
        .map(|notice| display_privacy_notice(style, notice));
    style
        .box_()
        .child(
            div()
                .relative()
                .flex()
                .flex_col()
                .gap_2()
                .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
                .child(style.muted(behaviour))
                .when(owner.shortcuts_available(), |card| {
                    card.child(style.muted(shortcuts))
                })
                .child(style.muted(menu))
                .when_some(notice, |card, notice| card.child(style.muted(notice)))
                .when_some(accessibility, |details, frame| {
                    let label = [
                        Some(title),
                        Some(behaviour),
                        owner.shortcuts_available().then_some(shortcuts),
                        Some(menu),
                        notice,
                    ]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" ");
                    details.child(frame.marker(
                        AccessibilityTarget::DisplayPrivacyDisclosure,
                        label,
                        None,
                    ))
                }),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .child(style.setup_control(
                    cx,
                    accessibility,
                    AccessibilityTarget::BeginDisplayPrivacy,
                    "display-privacy-begin",
                    style.t("Hide Freely", "Скрыть Freely"),
                    true,
                ))
                .child(style.setup_control(
                    cx,
                    accessibility,
                    AccessibilityTarget::CancelDisplayPrivacy,
                    "display-privacy-cancel",
                    style.t("Cancel", "Отмена"),
                    false,
                )),
        )
}

fn render_desktop(
    desktop: &Desktop,
    view: &SetupWindow,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    if let Some(settings) = view
        .context_settings
        .as_ref()
        .filter(|_| desktop.meeting.is_none() && !desktop.stopping)
    {
        return context_settings::render(settings, style, cx);
    }
    let shortcut_editor = view.hint_shortcut_editor.as_ref().filter(|_| {
        !desktop.stopping
            && desktop
                .meeting
                .as_ref()
                .is_none_or(|live| !live.confirm_end)
    });
    let content = if let Some(editor) = shortcut_editor {
        render_hint_shortcut_editor(
            desktop,
            editor,
            view.translucent_backdrop,
            accessibility,
            style,
            cx,
        )
    } else {
        match desktop.meeting.as_ref() {
            Some(live) => render_meeting(live, view, accessibility, style, cx),
            None if desktop.stopping => {
                div().child(style.t("Ending meeting…", "Завершаем встречу…"))
            }
            None if view.pending_plan_start.is_some() => style
                .box_()
                .child(
                    style.muted(if desktop.settings.grok_build_answer.is_some() {
                        style.t(
                            "Checking the selected Grok Build model…",
                            "Проверяем выбранную модель Grok Build…",
                        )
                    } else {
                        style.t(
                            "Checking the selected ChatGPT account and model…",
                            "Проверяем выбранный аккаунт ChatGPT и модель…",
                        )
                    }),
                )
                .when_some(selected_answer(desktop, style), |panel, model| {
                    panel.child(style.muted(model))
                })
                .child(style.control(
                    cx,
                    "cancel-plan-start",
                    style.t("Cancel start", "Отменить запуск"),
                    false,
                    SetupWindow::cancel_pending_plan_start,
                )),
            None => match (
                &view.chatgpt_settings,
                &view.grok_build_settings,
                &view.speech_consent,
                &view.speech_setup,
                &view.answer_setup,
            ) {
                (Some(settings), _, _, _, _) => chatgpt_settings::render(settings, style, cx),
                (_, Some(settings), _, _, _) => {
                    grok_build_settings::render(desktop, settings, style, cx)
                }
                (_, _, Some(start), _, _) => {
                    render_speech_consent(desktop, &start.consent, accessibility, style, cx)
                }
                (_, _, _, Some(editor), _) => {
                    render_speech_setup(desktop, editor, false, style, cx)
                }
                (_, _, _, _, Some(editor)) => {
                    render_answer_setup(desktop, editor, accessibility, false, style, cx)
                }
                _ => render_setup(
                    desktop,
                    view.transcription_only,
                    view.local_model_options_open,
                    view.meeting_context_draft.as_ref(),
                    accessibility,
                    style,
                    cx,
                ),
            },
        }
    };
    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(content)
        .when(view.can_open_settings(), |column| {
            column.child(style.actions_button(cx))
        })
        .when(view.diagnostics_visible(), |column| {
            column.child(diagnostics::render(view, None, style, cx))
        })
        .when(
            desktop.meeting.is_none()
                && !desktop.stopping
                && view.speech_consent.is_none()
                && view.pending_plan_start.is_none(),
            |element| element.child(render_updates(&desktop.update_check, style, cx)),
        )
        .when_some(desktop.error.as_ref(), |element, error| {
            let meeting_accessibility = accessibility.filter(|_| {
                view.next_answer_language().is_some()
                    || desktop
                        .meeting
                        .as_ref()
                        .is_some_and(|live| live.confirm_end && !live.saving)
            });
            element.child(style.window_feedback(error.clone(), meeting_accessibility))
        })
}

fn render_updates(state: &UpdateCheck, style: Style, cx: &Context<SetupWindow>) -> Div {
    let status = match state {
        UpdateCheck::Idle => None,
        UpdateCheck::Checking => Some(
            style
                .t("Checking for updates…", "Проверяем обновления…")
                .into(),
        ),
        UpdateCheck::Checked(UpdateStatus::Current) => Some(
            style
                .t(
                    "Freely is up to date.",
                    "Установлена актуальная версия Freely.",
                )
                .into(),
        ),
        UpdateCheck::Checked(UpdateStatus::Available(tag)) => Some(format!(
            "{} {tag}",
            style.t("Available version", "Доступная версия"),
        )),
        UpdateCheck::Checked(UpdateStatus::Unpublished) => Some(
            style
                .t("Stable release pending.", "Ожидается стабильный выпуск.")
                .into(),
        ),
        UpdateCheck::Failed => Some(
            style
                .t("Update check failed.", "Не удалось проверить обновления.")
                .into(),
        ),
    };
    style
        .box_()
        .when_some(status, |card, status| card.child(style.muted(status)))
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .when(!matches!(state, UpdateCheck::Checking), |actions| {
                    actions.child(style.control(
                        cx,
                        "check-for-updates",
                        style.t("Check for updates", "Проверить обновления"),
                        false,
                        SetupWindow::check_updates,
                    ))
                })
                .when(
                    matches!(state, UpdateCheck::Checked(UpdateStatus::Available(_))),
                    |actions| {
                        actions.child(style.control(
                            cx,
                            "open-freely-release",
                            style.t("Open release page", "Открыть страницу выпуска"),
                            true,
                            |_, cx| cx.open_url(RELEASES_URL),
                        ))
                    },
                ),
        )
}

fn render_welcome(
    desktop: &Desktop,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let language_label = match style.language {
        InterfaceLanguage::English => "Русский",
        InterfaceLanguage::Russian => "English",
    };
    let title = style.t("Welcome to Freely", "Добро пожаловать в Freely");
    let sources = style.t(
        "When you select Start meeting, Freely listens to the microphone and meeting app you choose.",
        "После нажатия «Начать встречу» Freely захватывает звук с выбранного микрофона и из выбранного приложения.",
    );
    let privacy = style.t(
        "Local transcription keeps audio on this PC. Cloud transcription needs separate approval to send audio. The selected AI receives conversation context for requested answers and automatic hints when enabled.",
        "При локальной расшифровке звук остаётся на компьютере. Для облачной расшифровки нужно отдельное согласие на отправку звука. Выбранный ИИ получает контекст разговора для ответов по запросу и для автоматических подсказок, если они включены.",
    );
    div()
        .flex()
        .flex_col()
        .gap_4()
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .text_xl()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title),
                )
                .child(style.setup_control(
                    cx,
                    accessibility,
                    AccessibilityTarget::WelcomeLanguage,
                    "welcome-language",
                    language_label,
                    false,
                )),
        )
        .child(
            div()
                .relative()
                .flex()
                .flex_col()
                .gap_4()
                .child(style.muted(sources))
                .child(style.muted(privacy))
                .when_some(accessibility, |intro, frame| {
                    intro.child(frame.marker(
                        AccessibilityTarget::WelcomeIntro,
                        format!("{title}. {sources} {privacy}"),
                        None,
                    ))
                }),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .child(style.setup_control(
                    cx,
                    accessibility,
                    AccessibilityTarget::WelcomeLocal,
                    "welcome-local",
                    style.t(
                        "Start with local transcription",
                        "Начать с локальной расшифровки",
                    ),
                    true,
                ))
                .child(style.setup_control(
                    cx,
                    accessibility,
                    AccessibilityTarget::WelcomeConnectAnswers,
                    "welcome-connect-ai",
                    style.t("Connect AI", "Подключить ИИ"),
                    false,
                )),
        )
        .when_some(desktop.error.as_ref(), |welcome, error| {
            welcome.child(style.muted(error.clone()))
        })
}

fn render_setup(
    desktop: &Desktop,
    transcription_only: bool,
    model_options_open: bool,
    context_draft: Option<&MeetingContextDraft>,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let alternate = match style.language {
        InterfaceLanguage::English => "Русский",
        InterfaceLanguage::Russian => "English",
    };
    div()
        .flex()
        .flex_col()
        .gap_4()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_xl()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(style.t("Prepare a meeting", "Подготовка к встрече")),
                )
                .child(div().flex().flex_wrap().gap_2()
                    .child(style.setup_control(
                        cx,
                        accessibility,
                        AccessibilityTarget::Language,
                        "language",
                        alternate,
                        false,
                    ))
                    .child(style.setup_control(
                        cx,
                        accessibility,
                        AccessibilityTarget::OpenSettings,
                        "open-settings",
                        style.t("Settings", "Настройки"),
                        false,
                    )),
                ),
        )
        .child(style.muted(if desktop.settings.cloud_speech.is_some() {
            style.t(
                "Confirm which audio to share with the transcription provider before you start.",
                "Перед началом подтвердите, какие источники звука получит провайдер расшифровки.",
            )
        } else {
            style.t(
                "Transcription is local by default. Cloud transcription requires your approval before audio is sent. Capture starts when you start the meeting.",
                "По умолчанию расшифровка локальная. Для отправки звука в облачный сервис нужно ваше согласие. Захват начнётся после запуска встречи.",
            )
        }))
        .when(
            desktop.settings.cloud_speech.is_none()
                || matches!(desktop.local_model.state, ModelState::Downloading),
            |panel| {
                panel.child(render_model(
                    desktop,
                    model_options_open,
                    true,
                    accessibility,
                    style,
                    cx,
                ))
            },
        )
        .child(render_speech_preferences(desktop, accessibility, style, cx))
        .child(render_sources(desktop, accessibility, style, cx))
        .child(meeting_context::render(context_draft, style, cx))
        .child(render_answer_preferences(desktop, accessibility, style, cx).when(
            desktop.has_answer_provider(),
            |card| {
                let (status, target, label) = if transcription_only {
                    (
                        style.t(
                            "Transcription only for this meeting. Freely will skip the saved answer model.",
                            "На этой встрече будет только расшифровка. Freely не будет использовать сохранённую модель ответов.",
                        ),
                        AccessibilityTarget::UseSavedAnswerModel,
                        style.t("Use saved answer model", "Использовать сохранённую модель ответов"),
                    )
                } else {
                    (
                        style.t(
                            "Answers are enabled for this meeting.",
                            "На этой встрече включены ответы.",
                        ),
                        AccessibilityTarget::UseTranscriptionOnly,
                        style.t("Transcription only", "Только расшифровка"),
                    )
                };
                card.child(transcription_status(status, accessibility, style))
                    .child(style.setup_control(cx, accessibility, target, "meeting-answer-mode", label, false))
            },
        ))
        .child(style.setup_control(
            cx,
            accessibility,
            AccessibilityTarget::OpenShortcuts,
            "hint-shortcut-settings",
            &format!(
                "{} · {}",
                style.t("Interface and shortcuts", "Интерфейс и клавиши"),
                configured_hint_label(desktop, style),
            ),
            false,
        ))
        .when(desktop.can_start(), |container| {
            container.child(style.setup_control(
                cx,
                accessibility,
                AccessibilityTarget::StartMeeting,
                "start",
                style.t("Start meeting", "Начать встречу"),
                true,
            ))
        })
}

fn transcription_status(
    status: &'static str,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
) -> Div {
    style.muted(status).when_some(accessibility, |row, frame| {
        row.relative().child(frame.marker(
            AccessibilityTarget::AnswerModeStatus,
            status.into(),
            None,
        ))
    })
}

fn render_whisper_language(
    saved: &str,
    meeting: Option<(uuid::Uuid, &DesktopLocalSpeechModel)>,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let language = saved;
    #[cfg(feature = "whisper-local")]
    let language = freely_stt::whisper_cpp::normalize_whisper_language(Some(language))
        .map_or(language, |code| code.unwrap_or("auto"));
    let choices = [
        (
            AccessibilityTarget::WhisperLanguageAuto,
            "whisper-language-auto",
            style.t("Automatically detect", "Определять автоматически"),
        ),
        (
            AccessibilityTarget::WhisperLanguageEnglish,
            "whisper-language-english",
            style.t("English", "Английский"),
        ),
        (
            AccessibilityTarget::WhisperLanguageRussian,
            "whisper-language-russian",
            style.t("Russian", "Русский"),
        ),
    ];
    let current = choices
        .iter()
        .find_map(|(target, _, label)| {
            (target.whisper_language() == Some(language)).then_some(*label)
        })
        .unwrap_or(language);
    let heading = if meeting.is_some() {
        style.t(
            "Whisper language for the next meeting",
            "Язык распознавания Whisper на следующей встрече",
        )
    } else {
        style.t("Whisper speech language", "Язык распознавания Whisper")
    };
    let title = format!("{heading} · {current}");
    let panel = if meeting.is_some() {
        div().flex().flex_wrap().items_center().gap_2()
    } else {
        style.box_()
    };
    panel
        .child(
            div()
                .child(title.clone())
                .when_some(accessibility, |row, frame| {
                    row.relative().child(frame.marker(
                        AccessibilityTarget::WhisperLanguageStatus,
                        title,
                        None,
                    ))
                }),
        )
        .when(meeting.is_none(), |panel| {
            panel.child(style.muted(style.t(
                "Applies when you start the next meeting.",
                "Применится при запуске следующей встречи.",
            )))
        })
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .children(choices.into_iter().map(|(target, id, label)| {
                    let emphasis = target.whisper_language() == Some(language);
                    if let Some((session, model)) = meeting {
                        let expected = WhisperLanguageSelection {
                            model: model.clone(),
                            language: saved.to_owned(),
                        };
                        style
                            .window_control(cx, id, label, emphasis, move |view, window, cx| {
                                if let Some(selected) = target.whisper_language() {
                                    view.choose_next_whisper_language(
                                        session, &expected, selected, window, cx,
                                    );
                                }
                            })
                            .when_some(accessibility, |button, frame| {
                                button.relative().child(frame.marker(
                                    target,
                                    format!("{heading} · {label}"),
                                    None,
                                ))
                            })
                    } else {
                        style.setup_control(cx, accessibility, target, id, label, emphasis)
                    }
                })),
        )
}

fn render_speech_preferences(
    desktop: &Desktop,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    style
        .box_()
        .when_some(desktop.settings.cloud_speech.as_ref(), |card, saved| {
            card.child(style.muted(format!(
                "{} · {} · {}",
                speech_provider_label(saved.provider, style),
                style.speech_region(saved.region),
                saved.model,
            )))
            .when(exact_locale(saved).is_some(), |card| {
                card.child(render_pinned_speech_details(saved, style))
            })
            .when_some(chunked_speech_details(saved).ok(), |card, details| {
                card.child(render_chunked_details(&details, style))
            })
        })
        .child(style.choice_control(
            cx,
            accessibility,
            "configure-cloud-speech",
            style.t(
                "Cloud transcription settings",
                "Настройки облачной расшифровки",
            ),
            false,
            AccessibilityChoice::Audio(AudioChoice::SpeechSettings),
        ))
}

fn render_answer_preferences(
    desktop: &Desktop,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    style
        .box_()
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .child(style.t("Answer model", "Модель ответов")),
        )
        .child(match selected_answer(desktop, style) {
            Some(saved) => style.muted(saved),
            None => style.muted(style.t(
                "Optional. Connect an answer model.",
                "Необязательно. Подключите модель для ответов.",
            )),
        })
        .child(style.setup_control(
            cx,
            accessibility,
            AccessibilityTarget::ConnectAnswers,
            "configure-answers",
            style.t("Connect AI", "Подключить ИИ"),
            false,
        ))
}

fn render_speech_setup(
    desktop: &Desktop,
    editor: &SpeechSetup,
    in_settings: bool,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let card = style
        .box_()
        .child(
            div()
                .text_xl()
                .font_weight(FontWeight::SEMIBOLD)
                .child(style.t("Cloud transcription", "Облачная расшифровка")),
        )
        .child(style.control(
            cx,
            "speech-back",
            if editor.verifying {
                style.t("Cancel verification", "Отменить проверку")
            } else if in_settings {
                style.t("Back to audio and speech", "К настройкам звука и речи")
            } else {
                style.t("Back to preparation", "К подготовке встречи")
            },
            false,
            SetupWindow::close_speech_setup,
        ))
        .when_some(desktop.settings.cloud_speech.as_ref(), |card, saved| {
            card.child(style.muted(format!(
                "{} · {} · {} · {}",
                style.t("Selected", "Выбрано"),
                speech_provider_label(saved.provider, style),
                style.speech_region(saved.region),
                saved.model,
            )))
            .when(exact_locale(saved).is_some(), |card| {
                card.child(render_pinned_speech_details(saved, style))
            })
            .when_some(chunked_speech_details(saved).ok(), |card, details| {
                card.child(render_chunked_details(&details, style))
            })
            .when(
                !editor.verifying && editor.chunked_review.is_none(),
                |card| {
                    card.child(style.control(
                        cx,
                        "use-local-speech",
                        style.t(
                            "Use local transcription",
                            "Использовать локальную расшифровку",
                        ),
                        false,
                        SetupWindow::use_local_speech,
                    ))
                },
            )
        })
        .when_some(editor.error.as_ref(), |card, error| {
            card.child(style.muted(error.clone()))
        });
    if editor.verifying {
        return card.child(style.muted(if editor.checking_azure_key() {
            style.t(
                "Checking the Azure key for the selected region…",
                "Проверяем ключ Azure для выбранного региона…",
            )
        } else if editor.provider.is_chunked() {
            style.t(
                "Sending the generated audio and checking the response…",
                "Отправляем искусственный звук и проверяем ответ…",
            )
        } else {
            style.t("Checking connection…", "Проверяем подключение…")
        }));
    }
    if let Some(review) = &editor.chunked_review {
        return card
            .child(div().font_weight(FontWeight::SEMIBOLD).child(style.t(
                "Review the transcription test",
                "Проверьте параметры теста",
            )))
            .child(format!("{} · {} · {}", review.details.recipient.provider, style.speech_region(editor.region), review.details.recipient.model_id))
            .child(format!("{} · {}", style.t("Speech language", "Язык речи"), review.speech_language()))
            .child(render_chunked_details(&review.details, style))
            .child(style.muted(if review.azure_key_needed {
                style.t(
                    "First check the key with Azure in the selected region. The key check sends no audio.",
                    "Сначала проверьте ключ в выбранном регионе Azure. На этом шаге звук не отправляется.",
                )
            } else {
                style.t(
                    "Freely will upload generated audio to this exact endpoint. The service may charge for the request. The test uses silence generated by Freely.",
                    "Freely отправит искусственный звук по этому адресу. Сервис может начислить плату за запрос. В тесте используется сгенерированная тишина.",
                )
            }))
            .when(editor.provider == CloudSpeechProvider::AzureFast && !review.azure_key_needed, |card| {
                card.child(style.muted(style.t(
                    "Azure accepted the key for this region.",
                    "Azure принял ключ для этого региона.",
                )))
            })
            .child(div().flex().flex_wrap().gap_2()
                .child(style.control(cx, "cancel-chunked-test", style.t("Back to connection", "К параметрам подключения"), false, SetupWindow::cancel_chunked_test))
                .when(review.azure_key_needed, |actions| actions.child(style.control(
                    cx, "check-azure-speech-key", style.t("Check Azure key", "Проверить ключ Azure"), true, SetupWindow::check_azure_speech_key,
                )))
                .when(!review.azure_key_needed, |actions| actions.child(style.control(
                    cx, "confirm-chunked-test", style.t("Send test audio and save", "Отправить тестовый звук и сохранить"), true, SetupWindow::confirm_chunked_test,
                )))
            );
    }

    let aws = editor.provider == CloudSpeechProvider::AwsTranscribe;
    let azure = editor.provider == CloudSpeechProvider::AzureFast;
    let google = editor.provider == CloudSpeechProvider::GoogleCloudSpeech;
    let yandex = editor.provider == CloudSpeechProvider::YandexSpeechKit;
    let regional = CloudSpeechProvider::REGIONAL_PROVIDERS.contains(&editor.provider);
    let chunked = editor.provider.is_chunked();
    let compatible = editor.provider == CloudSpeechProvider::OpenAiCompatibleTranscription;
    let reused_aws_credentials = editor
        .saved_aws_scope(desktop.settings.cloud_speech.as_ref())
        .is_some();
    let show_key =
        !compatible || editor.authentication == Some(CompatibleSpeechAuthentication::ApiKey);
    let credential_ready = if show_key {
        editor.key.read(cx).has_secret() || reused_aws_credentials
    } else {
        editor.authentication == Some(CompatibleSpeechAuthentication::NoAuth)
    };
    card
    .child(style.muted(style.t("Realtime transcription", "Потоковая расшифровка")))
    .child(
        div().flex().flex_wrap().gap_2().children(
            CloudSpeechProvider::API_KEY_PROVIDERS
                .into_iter()
                .chain([CloudSpeechProvider::AwsTranscribe])
                .chain(CloudSpeechProvider::REGIONAL_PROVIDERS.into_iter().filter(|provider| !provider.is_chunked()))
                .enumerate()
                .map(|(index, provider)| {
                    style.control(
                        cx,
                        ("speech-provider", index),
                        speech_provider_label(provider, style),
                        editor.provider == provider,
                        move |view, cx| view.choose_speech_provider(provider, cx),
                    )
                }),
        ),
    )
    .child(style.muted(style.t("Completed audio chunks", "Завершённые фрагменты звука")))
    .child(div().flex().flex_wrap().gap_2().children(
        CloudSpeechProvider::CHUNKED_PROVIDERS.into_iter()
            .chain(CloudSpeechProvider::REGIONAL_PROVIDERS.into_iter().filter(|provider| provider.is_chunked()))
            .enumerate().map(|(index, provider)| {
            style.control(
                cx, ("chunked-speech-provider", index), speech_provider_label(provider, style), editor.provider == provider,
                move |view, cx| view.choose_speech_provider(provider, cx),
            )
        }),
    ))
    .child(style.muted(if chunked {
        style.t(
            "This mode uploads completed audio chunks and displays final transcripts after the server responds.",
            "В этом режиме Freely отправляет завершённые фрагменты и показывает готовый текст после ответа сервера.",
        )
    } else {
        style.t(
            "Verification opens a connection without sending audio. Freely saves verified credentials in Windows Credential Manager.",
            "При проверке Freely подключается к сервису без отправки звука. Проверенные данные сохраняются в диспетчере учётных данных Windows.",
        )
    }))
    .child(style.muted(style.t("Service region", "Регион сервиса")))
    .when(editor.provider.regions().len() > 1, |card| {
        card.child(
            div().flex().flex_wrap().gap_2().children(
                editor.provider.regions().iter().copied()
                    .enumerate()
                    .map(|(index, region)| {
                        style.control(
                            cx,
                            ("speech-region", index),
                            style.speech_region(region),
                            editor.region == region,
                            move |view, cx| view.choose_speech_region(region, cx),
                        )
                    }),
            ),
        )
    })
    .when(editor.provider.regions().len() == 1, |card| {
        card.child(style.muted(style.speech_region(editor.region)))
    })
    .when(aws || regional, |card| {
        card.child(style.muted(if yandex {
            style.t("Speech language code (for example, ru-RU or auto)", "Код языка речи (например, ru-RU или auto)")
        } else {
            style.t("Speech language code (for example, en-US)", "Код языка речи (например, ru-RU)")
        }))
        .child(editor.speech_locale.clone())
    })
    .when(google, |card| {
        card.child(style.muted(style.t("Google Cloud project ID or number", "Идентификатор или номер проекта Google Cloud")))
            .child(editor.google_project.clone())
    })
    .when_some(streaming_regional_endpoint(editor.region, Some(editor.google_project.read(cx).value())), |card, endpoint| {
        card.child(style.muted(format!("{} · {endpoint}", style.t("Endpoint", "Адрес"))))
    })
    .when(azure, |card| {
        card.child(style.muted(style.t(
            "Azure uses its managed Fast Transcription model for the selected resource region. The regional key check and the audio test are separate.",
            "Azure использует управляемую модель Fast Transcription для выбранного региона ресурса. Проверка регионального ключа и тест со звуком выполняются отдельно.",
        )))
        .when_some(azure_endpoint(editor.region), |card, endpoint| {
            card.child(style.muted(format!("{} · {endpoint}", style.t("Endpoint", "Адрес"))))
        })
    })
    .when(editor.provider == CloudSpeechProvider::GroqWhisper, |card| {
        card.child(style.muted(format!(
            "{} · {}",
            style.t("Endpoint", "Адрес"),
            freely_cloud_stt::chunked::GROQ_ENDPOINT,
        )))
    })
    .when(compatible, |card| {
        card
            .child(style.muted(style.t(
                "Full transcription URL ending in /audio/transcriptions",
                "Полный адрес распознавания с окончанием /audio/transcriptions",
            )))
            .child(editor.endpoint.clone())
            .child(style.muted(style.t("Authentication", "Аутентификация")))
            .child(div().flex().flex_wrap().gap_2().children(
                [CompatibleSpeechAuthentication::ApiKey, CompatibleSpeechAuthentication::NoAuth]
                    .into_iter().enumerate().map(|(index, auth)| style.control(
                        cx, ("chunked-speech-auth", index), speech_authentication(auth, style),
                        editor.authentication == Some(auth),
                        move |view, cx| view.choose_speech_authentication(auth, cx),
                    )),
            ))
    })
    .child(style.muted(if aws {
        style.t(
            "AWS language model. Use (standard) or the exact custom model name in the selected region.",
            "Языковая модель AWS. Укажите (standard) или точное имя пользовательской модели в выбранном регионе.",
        )
    } else {
        style.t("Model ID", "Идентификатор модели")
    }))
    .when(!azure, |card| card.child(editor.model.clone()))
    .when(azure, |card| card.child(style.muted(editor.model.read(cx).value().to_owned())))
    .when(show_key, |card| {
        card.child(style.muted(speech_credential_label(editor.provider, style)))
            .child(editor.key.clone())
    })
    .when(reused_aws_credentials, |card| {
        card.child(style.muted(style.t(
            "Leave this field empty to reuse the saved credentials for this region.",
            "Оставьте поле пустым, чтобы использовать сохранённые данные для этого региона.",
        )))
    })
    .when(aws, |card| {
        card.child(style.muted(style.t(
            "AWS bills the AWS account for transcription. Meeting audio is sent to the selected region after you allow it.",
            "Плата за распознавание начисляется аккаунту AWS. С вашего разрешения звук встречи отправляется в выбранный регион.",
        )))
    })
    .when(
        editor.provider.regions().contains(&editor.region)
            && !editor.model.read(cx).value().trim().is_empty()
            && (!compatible || !editor.endpoint.read(cx).value().is_empty())
            && (!regional || !editor.speech_locale.read(cx).value().is_empty())
            && (!google || !editor.google_project.read(cx).value().is_empty())
            && credential_ready,
        |card| {
            card.child(style.control(
                cx,
                "verify-cloud-speech",
                if azure {
                    style.t("Review Azure connection", "Проверить параметры Azure")
                } else if chunked {
                    style.t("Review audio test", "Проверить параметры теста")
                } else {
                    style.t("Verify and save", "Проверить и сохранить")
                },
                true,
                SetupWindow::verify_speech_setup,
            ))
        },
    )
}

fn speech_provider_label(provider: CloudSpeechProvider, style: Style) -> &'static str {
    match provider {
        CloudSpeechProvider::GoogleCloudSpeech => "Google Cloud Speech-to-Text V2",
        CloudSpeechProvider::YandexSpeechKit => "Yandex SpeechKit v3",
        CloudSpeechProvider::OpenAiCompatibleTranscription => {
            style.t("OpenAI-compatible server", "Сервер, совместимый с OpenAI")
        }
        _ => provider.label(),
    }
}

fn speech_credential_label(provider: CloudSpeechProvider, style: Style) -> &'static str {
    match provider {
        CloudSpeechProvider::AwsTranscribe => style.t(
            "Paste one-line IAM JSON with accessKeyId and secretAccessKey. Include sessionToken for temporary credentials.",
            "Вставьте JSON одной строкой с полями accessKeyId и secretAccessKey. Для временных данных добавьте sessionToken.",
        ),
        CloudSpeechProvider::GoogleCloudSpeech => style.t(
            "OAuth access token for the selected Google Cloud project. When the token expires, enter a new one and verify it.",
            "Токен доступа OAuth для выбранного проекта Google Cloud. По истечении срока действия введите и проверьте новый токен.",
        ),
        CloudSpeechProvider::AzureFast => style.t(
            "Speech resource key for the selected Azure region.",
            "Ключ ресурса Speech для выбранного региона Azure.",
        ),
        CloudSpeechProvider::YandexSpeechKit => style.t(
            "API key of a service account with the ai.speechkit-stt.user role in the selected Yandex Cloud region.",
            "Ключ API сервисного аккаунта с ролью ai.speechkit-stt.user в выбранном регионе Yandex Cloud.",
        ),
        _ => style.t(
            "API key · Enter a new key to verify and save",
            "Ключ API · Для проверки и сохранения введите новый ключ",
        ),
    }
}

fn azure_endpoint(region: CloudSpeechRegion) -> Option<String> {
    let CloudSpeechRegion::AzureSpeech(region) = region else {
        return None;
    };
    freely_cloud_stt::chunked::azure_fast_endpoint(region.code())
        .ok()
        .map(|url| url.to_string())
}

fn streaming_regional_endpoint(region: CloudSpeechRegion, project: Option<&str>) -> Option<String> {
    match region {
        CloudSpeechRegion::GoogleCloudSpeech(region) => {
            let project = project.filter(|project| {
                !project.is_empty()
                    && project.bytes().all(|byte| {
                        byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'
                    })
            })?;
            let location = region.code();
            let region = location
                .parse::<freely_cloud_stt::google_speech::GoogleSpeechRegion>()
                .ok()?;
            Some(format!(
                "{}/v2/projects/{project}/locations/{location}/recognizers/_",
                region.endpoint()
            ))
        }
        CloudSpeechRegion::YandexSpeechKit(region) => {
            let region =
                freely_cloud_stt::yandex_speechkit::YandexSpeechKitRegion::from_id(region.code())?;
            Some(region.endpoint().into())
        }
        _ => None,
    }
}

fn render_pinned_speech_details(settings: &CloudSpeechSettings, style: Style) -> Div {
    div()
        .when_some(exact_locale(settings), |details, locale| {
            details.child(style.muted(format!(
                "{} · {locale}",
                style.t("Speech language", "Язык речи")
            )))
        })
        .when_some(settings.google_project.as_deref(), |details, project| {
            details.child(style.muted(format!(
                "{} · {project}",
                style.t("Google Cloud project", "Проект Google Cloud")
            )))
        })
        .when_some(
            streaming_regional_endpoint(settings.region, settings.google_project.as_deref()),
            |details, endpoint| {
                details.child(style.muted(format!("{} · {endpoint}", style.t("Endpoint", "Адрес"))))
            },
        )
}

#[cfg(test)]
mod regional_speech_tests {
    use super::*;
    use freely_desktop::cloud_speech::open_route;
    use freely_llm::InMemoryCredentialStore;
    use freely_storage::{GoogleCloudSpeechRegion, YandexSpeechKitRegion};

    #[test]
    fn regional_disclosure_matches_the_meeting_recipient() {
        let options = [
            CloudSpeechSettings::new_google(
                GoogleCloudSpeechRegion::Eu,
                "example-project".into(),
                "en-US".into(),
                "long".into(),
            ),
            CloudSpeechSettings::new_yandex(
                YandexSpeechKitRegion::Kazakhstan,
                "ru-RU".into(),
                "general:rc".into(),
            ),
        ];
        let vault = InMemoryCredentialStore::new(Some("fixture".into()));
        for settings in options {
            let route = open_route(&settings, "en", &vault).unwrap();
            let shown =
                streaming_regional_endpoint(settings.region, settings.google_project.as_deref())
                    .unwrap();
            assert_eq!(shown, route.recipient().endpoint);
        }
    }
}

fn speech_authentication(
    authentication: CompatibleSpeechAuthentication,
    style: Style,
) -> &'static str {
    match authentication {
        CompatibleSpeechAuthentication::ApiKey => style.t("API key", "Ключ API"),
        CompatibleSpeechAuthentication::NoAuth => {
            style.t("No authentication", "Без аутентификации")
        }
    }
}

fn render_chunked_details(details: &ChunkedSpeechDetails, style: Style) -> Div {
    let quiet = details.timing.quiet_period.as_millis();
    let maximum = details.timing.max_utterance.as_secs();
    let delay = match style.language {
        InterfaceLanguage::English => format!("Freely uploads after about {quiet} ms of silence or at the {maximum} s chunk limit. Final text appears after upload and server processing."),
        InterfaceLanguage::Russian => format!("Freely отправляет фрагмент примерно после {quiet} мс тишины или по достижении лимита в {maximum} с. Готовый текст появляется после отправки и обработки на сервере."),
    };
    div()
        .child(style.muted(format!(
            "{} · {}",
            style.t("Endpoint", "Адрес"),
            details.recipient.endpoint
        )))
        .child(style.muted(format!(
            "{} · {}",
            style.t("Authentication", "Аутентификация"),
            speech_authentication(details.authentication, style)
        )))
        .child(style.muted(delay))
        .when_some(details.minimum_billed_audio_per_request, |card, minimum| {
            let seconds = minimum.as_secs();
            card.child(style.muted(match style.language {
                InterfaceLanguage::English => {
                    format!("Groq bills at least {seconds} s of audio per request.")
                }
                InterfaceLanguage::Russian => {
                    format!("Groq тарифицирует не менее {seconds} с звука за запрос.")
                }
            }))
        })
}

fn render_speech_consent(
    desktop: &Desktop,
    consent: &SpeechConsent,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let audio = &consent.audio;
    let chunked = consent.settings.provider.is_chunked();
    let streaming_regional =
        !chunked && CloudSpeechProvider::REGIONAL_PROVIDERS.contains(&consent.settings.provider);
    let chunked_details = chunked_speech_details(&consent.settings).ok();
    let regional_endpoint = streaming_regional_endpoint(
        consent.settings.region,
        consent.settings.google_project.as_deref(),
    );
    let can_confirm = (!chunked || chunked_details.is_some())
        && (!streaming_regional || regional_endpoint.is_some());
    let mic = audio.microphone_device_uid.as_deref().map_or_else(
        || {
            style
                .t("Windows default", "По умолчанию в Windows")
                .to_owned()
        },
        |id| {
            desktop
                .microphones
                .iter()
                .find(|device| device.id == id)
                .map_or_else(|| id.to_owned(), |device| format!("{} · {id}", device.name))
        },
    );
    let system = match audio.system_scope {
        SystemAudioScope::AllSystemAudio => style
            .t("All system audio", "Весь системный звук")
            .to_owned(),
        SystemAudioScope::Application => audio.application_bundle_id.as_deref().map_or_else(
            || {
                style
                    .t("No application selected", "Приложение не выбрано")
                    .to_owned()
            },
            |id| {
                desktop
                    .applications
                    .iter()
                    .find(|app| app.id == id)
                    .map_or_else(|| id.to_owned(), |app| format!("{} · {id}", app.name))
            },
        ),
    };
    let title = style.t(
        "Share audio for transcription?",
        "Отправлять звук на расшифровку?",
    );
    let disclosure = if chunked {
        style.t(
                "During this meeting, Freely uploads completed audio chunks from the listed sources to this endpoint. The service may charge for each request.",
                "Во время встречи Freely отправляет завершённые фрагменты звука из указанных источников по этому адресу. Сервис может начислять плату за каждый запрос.",
            )
    } else if consent.settings.provider == CloudSpeechProvider::AwsTranscribe {
        style.t(
                "During this meeting, Freely sends audio from the listed sources to the selected AWS Region. Transcription is billed to the AWS account.",
                "Во время этой встречи Freely отправляет звук из указанных источников в выбранный регион AWS. Плата за распознавание начисляется аккаунту AWS.",
            )
    } else {
        style.t(
                "During this meeting, Freely will send live audio from these sources to the provider below. API charges may apply.",
                "Во время этой встречи Freely будет отправлять звук из указанных источников выбранному провайдеру. За использование API может взиматься плата.",
            )
    };
    let provider = format!(
        "{} · {}",
        style.t("Provider", "Провайдер"),
        speech_provider_label(consent.settings.provider, style)
    );
    let region = format!(
        "{} · {}",
        style.t("Region", "Регион"),
        style.speech_region(consent.settings.region)
    );
    let model = format!(
        "{} · {}",
        style.t("Model", "Модель"),
        consent.settings.model
    );
    let mic = audio
        .microphone_enabled
        .then(|| format!("{} · {mic}", style.source_name(AudioSource::LocalUser)));
    let system = audio
        .system_audio_enabled
        .then(|| format!("{} · {system}", style.source_name(AudioSource::SystemAudio)));
    let summary = accessibility.map(|frame| {
        let language = format!(
            "{} · {}",
            style.t("Speech language", "Язык речи"),
            exact_locale(&consent.settings).unwrap_or(&audio.speech_language)
        );
        let mut lines = vec![title, disclosure, &provider, &region, &model, &language];
        let endpoint = chunked_details
            .as_ref()
            .map(|details| details.recipient.endpoint.as_str())
            .or(regional_endpoint.as_deref());
        let endpoint =
            endpoint.map(|endpoint| format!("{} · {endpoint}", style.t("Endpoint", "Адрес")));
        if let Some(endpoint) = endpoint.as_deref() {
            lines.push(endpoint);
        }
        lines.extend(mic.as_deref());
        lines.extend(system.as_deref());
        frame.marker(
            AccessibilityTarget::SpeechConsentDisclosure,
            lines.join("\n"),
            None,
        )
    });
    style
        .box_()
        .relative()
        .children(summary)
        .child(
            div()
                .text_xl()
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        )
        .child(style.muted(disclosure))
        .child(provider)
        .child(region)
        .child(model)
        .when_some(chunked_details, |card, details| {
            card.child(render_chunked_details(&details, style))
        })
        .when(
            chunked && exact_locale(&consent.settings).is_none(),
            |card| {
                card.child(format!(
                    "{} · {}",
                    style.t("Speech language", "Язык речи"),
                    audio.speech_language
                ))
            },
        )
        .when(!can_confirm, |card| {
            card.child(style.muted(style.t(
                "The transcription endpoint could not be confirmed. Review the speech settings.",
                "Не удалось подтвердить адрес распознавания. Проверьте настройки речи.",
            )))
        })
        .when(exact_locale(&consent.settings).is_some(), |card| {
            card.child(render_pinned_speech_details(&consent.settings, style))
        })
        .children(mic)
        .children(system)
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .child(style.setup_control(
                    cx,
                    accessibility,
                    AccessibilityTarget::CancelSpeechConsent,
                    "cancel-cloud-speech-consent",
                    style.t("Cancel", "Отмена"),
                    false,
                ))
                .when(can_confirm, |actions| {
                    actions.child(style.setup_control(
                        cx,
                        accessibility,
                        AccessibilityTarget::ConfirmSpeechConsent,
                        "confirm-cloud-speech-consent",
                        style.t("Agree and start meeting", "Согласиться и начать встречу"),
                        true,
                    ))
                }),
        )
}

fn selected_answer(desktop: &Desktop, style: Style) -> Option<String> {
    if let Some(plan) = &desktop.settings.chatgpt_answer {
        return Some(format!(
            "{} · {}",
            style.t("ChatGPT plan", "Подписка ChatGPT"),
            plan.model_slug,
        ));
    }
    if let Some(saved) = &desktop.settings.grok_build_answer {
        return Some(format!("Grok Build · {}", saved.model));
    }
    if let Some(saved) = &desktop.settings.custom_answer {
        return Some(format!(
            "{} · {} · {} · {}",
            style.t("Custom server", "Свой сервер"),
            saved.endpoint.base_url,
            saved.model,
            style.t("Server billing", "Условия оплаты сервера"),
        ));
    }
    if let Some(saved) = &desktop.settings.api_answer {
        return Some(format!(
            "{} · {} · {}",
            saved.provider.label(),
            saved.model,
            style.t("API billing", "Оплата по API"),
        ));
    }
    desktop
        .settings
        .local_answer
        .as_ref()
        .map(|saved| saved.model.clone())
}

fn render_answer_setup(
    desktop: &Desktop,
    editor: &AnswerSetup,
    accessibility: Option<&AccessibilityFrame>,
    in_settings: bool,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let probe_status = |text: &str| {
        style
            .muted(text.to_owned())
            .when_some(accessibility, |status, frame| {
                status.relative().child(frame.marker(
                    AccessibilityTarget::AnswerProbeStatus,
                    text.to_owned(),
                    None,
                ))
            })
    };
    let answering_in_russian = desktop.settings.preferences.ai.answer_language == "Russian";
    let custom = editor.source == AnswerSource::Custom;
    let custom_base = custom.then(|| editor.canonical_custom_base(cx)).flatten();
    let saved_custom_key = custom && editor.can_reuse_custom_key(&desktop.settings, cx);
    let saved_key = desktop
        .settings
        .api_answer
        .as_ref()
        .is_some_and(|saved| editor.source == AnswerSource::Api(saved.provider));
    let setup = match editor.source {
        AnswerSource::Local(_) => div()
            .flex()
            .flex_col()
            .gap_2()
            .child(style.muted(style.t(
                "Start your local server. LM Studio can use remote machines if LM Link is configured.",
                "Запустите локальный сервер. LM Studio может использовать другие компьютеры через LM Link.",
            )))
            .child(style.muted(style.t("Server address", "Адрес сервера")))
            .child(editor.address.clone()),
        AnswerSource::Api(provider) => div()
            .flex()
            .flex_col()
            .gap_2()
            .child(style.muted(format!(
                "{} · {}",
                provider.label(),
                style.t("API billing", "Оплата по API"),
            )))
            .child(style.muted(style.t(
                "The provider receives a short test prompt during verification and conversation context when you request answers. Successful connections store the key in Windows Credential Manager.",
                "Провайдер получает короткий тестовый запрос при проверке и контекст разговора при запросе ответа. После проверки ключ сохраняется в диспетчере учётных данных Windows.",
            )))
            .when(!editor.has_pending_key(), |setup| {
                let label = if saved_key {
                    style.t(
                        "API key · Leave empty to use the saved key",
                        "Ключ API · Оставьте пустым, чтобы использовать сохранённый ключ",
                    )
                } else {
                    style.t("API key", "Ключ API")
                };
                setup.child(style.muted(label)).child(editor.key.clone())
            })
            .when(editor.has_pending_key(), |setup| {
                setup.child(style.control(
                    cx, "change-answer-key", style.t("Enter a different API key", "Ввести другой ключ API"),
                    false, SetupWindow::change_answer_key,
                ))
            }),
        AnswerSource::Custom => div()
            .flex()
            .flex_col()
            .gap_2()
            .child(style.muted(style.t(
                "OpenAI-compatible API base address, including its prefix such as /v1. Use HTTPS, or HTTP for a server on this PC.",
                "Базовый адрес API, совместимого с OpenAI, с префиксом, например /v1. Используйте HTTPS или HTTP для сервера на этом компьютере.",
            )))
            .child(editor.address.clone())
            .when_some(custom_base.as_deref(), |setup, base| {
                setup.child(style.muted(format!("{} · {base}", style.t("API destination", "Адрес подключения"))))
            })
            .child(div().flex().flex_wrap().gap_2()
                .children([CustomAuthChoice::ApiKey, CustomAuthChoice::NoAuth].into_iter().enumerate().map(|(index, choice)| {
                    let label = match choice {
                        CustomAuthChoice::ApiKey => style.t("API key", "Ключ API"),
                        CustomAuthChoice::NoAuth => style.t("No authentication", "Без аутентификации"),
                    };
                    style.control(cx, ("custom-answer-auth", index), label, editor.custom_auth == Some(choice),
                        move |view, cx| view.choose_custom_answer_auth(choice, cx))
                })))
            .when(editor.custom_auth == Some(CustomAuthChoice::ApiKey), |setup| {
                setup
                    .child(style.muted(style.t(
                        "The server receives this key when Freely reads its catalog, checks a model, or requests answers.",
                        "Сервер получает этот ключ при загрузке каталога, проверке модели и запросах ответов.",
                    )))
                    .when(editor.has_staged_custom_key(), |setup| {
                        setup.child(style.control(
                            cx, "change-custom-answer-key", style.t("Enter a different API key", "Ввести другой ключ API"),
                            false, SetupWindow::change_answer_key,
                        ))
                    })
                    .when(!editor.has_staged_custom_key(), |setup| {
                        setup.when(saved_custom_key, |setup| setup.child(style.muted(style.t(
                            "Leave empty to reuse the saved key for this exact API address.",
                            "Оставьте поле пустым, чтобы использовать сохранённый ключ для этого адреса API.",
                        ))))
                        .child(editor.key.clone())
                    })
            }),
    };
    let can_load = if custom {
        custom_base.is_some()
            && match editor.custom_auth {
                Some(CustomAuthChoice::ApiKey) => {
                    editor.has_staged_custom_key()
                        || saved_custom_key
                        || editor.key.read(cx).has_secret()
                }
                Some(CustomAuthChoice::NoAuth) => true,
                None => false,
            }
    } else {
        matches!(editor.source, AnswerSource::Local(_))
            || editor.has_pending_key()
            || saved_key
            || editor.key.read(cx).has_secret()
    };
    let mut body = style.box_()
        .child(div().text_xl().font_weight(FontWeight::SEMIBOLD).child(style.t("Answer model", "Модель ответов")))
        .child(style.setup_control(cx, accessibility, AccessibilityTarget::BackFromAnswers, "answer-back", if in_settings {
            style.t("Back to answer models", "К моделям ответов")
        } else {
            style.t("Back to preparation", "К подготовке встречи")
        }, false))
        .when_some(selected_answer(desktop, style), |body, configured| {
            body.child(style.muted(format!("{} · {}", style.t("Selected", "Выбрано"), configured)))
                .when(desktop.settings.custom_answer.is_some(), |body| {
                    body.child(style.muted(style.t(
                        "Text streaming verified for the saved model.",
                        "Потоковый текст проверен для сохранённой модели.",
                    )))
                })
                .when(editor.probing.is_none() && desktop.settings.grok_build_answer.is_none(), |body| {
                    body.child(style.control(cx, "answer-disconnect", style.t("Disconnect", "Отключить"), false, SetupWindow::disconnect_answers))
                })
        })
        .when_some(
            desktop.settings.api_answer.as_ref().filter(|saved| {
                saved.provider.supports_image_probe()
                    && editor.source == AnswerSource::Api(saved.provider)
            }),
            |body, saved| {
                body.when(saved.image_input_verified() && editor.probing.is_none() && editor.error.is_none(), |body| {
                    body.child(probe_status(style.t(
                        "Image input verified",
                        "Приём изображений проверен",
                    )))
                })
                .when(editor.can_verify_saved_image(saved, cx), |body| {
                    let shown = saved.clone();
                    let label = style.t("Test image input", "Проверить приём изображений");
                    let disclosure = style.t(
                        "This sends a synthetic image to the saved model and may incur API charges.",
                        "Проверка отправляет искусственное изображение в сохранённую модель. За запрос может взиматься плата по API.",
                    );
                    body.child(style.muted(disclosure))
                    .child(style.control(
                        cx,
                        "verify-saved-answer-image",
                        label,
                        false,
                        move |view, cx| view.verify_saved_answer_image(&shown, cx),
                    ).when_some(accessibility, |button, frame| {
                        let name = format!("{label} · {} · {}. {disclosure}", saved.provider.label(), saved.model);
                        button.relative().child(frame.marker(AccessibilityTarget::TestImage, name, None))
                    }))
                })
            },
        )
        .child(style.control(
            cx,
            "open-chatgpt-settings",
            style.t("Use a ChatGPT plan", "Использовать план ChatGPT"),
            false,
            SetupWindow::open_chatgpt_settings,
        ))
        .child(style.control(
            cx,
            "open-grok-build-settings",
            style.t("Connect Grok Build", "Подключить Grok Build"),
            false,
            SetupWindow::open_grok_build_settings,
        ))
        .child(style.muted(style.t("Local servers", "Локальные серверы")))
        .child(div().flex().flex_wrap().gap_2().children(PROFILES.into_iter().enumerate().map(|(index, (profile, label))| {
            let source = AnswerSource::Local(profile);
            style.control(cx, ("answer-profile", index), label, editor.source == source, move |view, cx| {
                view.choose_answer_source(source, cx);
            })
        })))
        .child(style.control(
            cx, "answer-custom-server", style.t("Custom OpenAI-compatible server", "Свой сервер, совместимый с OpenAI"),
            custom, |view, cx| view.choose_answer_source(AnswerSource::Custom, cx),
        ))
        .child(style.muted(style.t("Cloud providers · API key", "Облачные провайдеры · ключ API")))
        .child(div().flex().flex_wrap().gap_2().children(ApiAnswerProvider::ALL.into_iter().enumerate().map(|(index, provider)| {
            let source = AnswerSource::Api(provider);
            style.control(cx, ("answer-api-provider", index), provider.label(), editor.source == source, move |view, cx| {
                view.choose_answer_source(source, cx);
            })
        })))
        .child(setup)
        .child(
            div().flex().flex_wrap().gap_2()
                .child(style.control(cx, "answer-language", if answering_in_russian {
                    style.t("Answers in Russian", "Ответы на русском")
                } else {
                    style.t("Answers in English", "Ответы на английском")
                }, false, move |view, cx| {
                    view.edit_settings(cx, |settings| {
                        settings.preferences.ai.answer_language = if answering_in_russian {"English"} else {"Russian"}.into();
                    });
                }))
                .when(can_load && editor.probing.is_none(), |controls| {
                    controls.child(style.control(
                        cx, "load-answer-models", style.t("Load models", "Загрузить список моделей"),
                        true, SetupWindow::load_answer_models,
                    ))
                })
        )
        .when_some(editor.error.as_ref(), |body, error| body.child(probe_status(error)))
        .when(editor.cleanup_error, |body| body.child(style.muted(style.t(
            "Connection updated. Windows could not remove the previous key from Credential Manager.",
            "Подключение обновлено. Windows не удалось удалить предыдущий ключ из диспетчера учётных данных.",
        ))));
    if let Some(probe) = editor.probing {
        return body.child(probe_status(match probe {
            Probe::Catalog => style.t("Reading model catalog…", "Читаем список моделей…"),
            Probe::Model => style.t(
                "Testing streaming with a sample prompt…",
                "Проверяем потоковый ответ на тестовый запрос…",
            ),
            Probe::Image => style.t(
                "Testing image input for the saved model…",
                "Проверяем приём изображений в сохранённой модели…",
            ),
        }));
    }
    if let Some((model, recipient)) = editor
        .custom_model
        .as_ref()
        .zip(editor.custom_test_destination())
    {
        return body.child(
            style.box_()
                .child(style.muted(format!("{} · {model}", style.t("Model", "Модель"))))
                .child(style.muted(format!("{} · {recipient}", style.t("Test destination", "Адрес тестового запроса"))))
                .child(style.muted(style.t(
                    "The test sends a synthetic text prompt and may incur charges set by this server. Future answers you request send your question and relevant meeting text to this server.",
                    "Тест отправляет искусственный текстовый запрос. Сервер может начислить плату. Когда вы запрашиваете ответ, Freely отправляет этому серверу ваш вопрос и относящийся к нему текст встречи.",
                )))
                .child(style.control(
                    cx, "cancel-custom-answer-test", style.t("Back to models", "К списку моделей"),
                    false, SetupWindow::cancel_custom_answer_test,
                ))
                .child(style.control(
                    cx, "confirm-custom-answer-test", style.t("Send text test and use model", "Отправить текстовый тест и подключить модель"),
                    true, SetupWindow::confirm_custom_answer_test,
                )),
        );
    }
    if let Some(models) = &editor.models {
        if models.is_empty() {
            return body.child(style.muted(style.t(
                "The connection lists no available models.",
                "Подключение не вернуло доступных моделей.",
            )));
        }
        let api = matches!(editor.source, AnswerSource::Api(_));
        body = if custom {
            body.child(style.muted(style.t(
                "Choose an exact model to review the text test.",
                "Выберите точную модель, чтобы проверить параметры текстового теста.",
            )))
        } else if api {
            body.child(style.muted(style.t(
                "Select a model to send a short test. The provider may charge for this request.",
                "Выберите модель для короткого теста. Провайдер может взимать плату за этот запрос.",
            )))
        } else {
            body.child(style.muted(style.t(
                "Choose a model to test and use",
                "Выберите модель для проверки и подключения",
            )))
        };
        let from = editor.page * PAGE_SIZE;
        body = body.children(models.iter().enumerate().skip(from).take(PAGE_SIZE).map(
            |(index, model)| {
                let model = model.clone();
                let label = if api {
                    format!(
                        "{} · {model}",
                        style.t("Test and select", "Проверить и выбрать")
                    )
                } else {
                    model.clone()
                };
                style.control(
                    cx,
                    ("answer-model", index),
                    label,
                    false,
                    move |view, cx| {
                        view.verify_answer_model(&model, cx);
                    },
                )
            },
        ));
        body = body.child(
            div()
                .flex()
                .gap_2()
                .when(from != 0, |element| {
                    element.child(style.control(
                        cx,
                        "answer-prev",
                        style.t("Previous", "Назад"),
                        false,
                        |view, cx| view.answer_model_page(false, cx),
                    ))
                })
                .when(from + PAGE_SIZE < models.len(), |element| {
                    element.child(style.control(
                        cx,
                        "answer-next",
                        style.t("Next", "Далее"),
                        false,
                        |view, cx| view.answer_model_page(true, cx),
                    ))
                }),
        );
    }
    body
}

fn render_model(
    desktop: &Desktop,
    options_open: bool,
    show_recommendations: bool,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    const MIB: f64 = 1024.0 * 1024.0;
    let selected = &desktop.settings.local_speech;
    let prepared = &desktop.local_model;
    let matches_selection = &prepared.selection == selected;
    let installation = prepared
        .installation
        .as_deref()
        .filter(|_| matches_selection);
    let installation_paths = || {
        installation
            .into_iter()
            .flat_map(|installation| installation.installers())
            .map(move |installer| {
                style.muted(installer.installation_path().to_string_lossy().into_owned())
            })
    };
    let (current, total) = installation.map_or((0, 0), model_bytes);
    let name = match selected {
        DesktopLocalSpeechModel::Parakeet => style.t(
            "Parakeet TDT v3 · Recommended",
            "Parakeet TDT v3 · Рекомендуется",
        ),
        DesktopLocalSpeechModel::Whisper { model_id } => model_id.as_str(),
    };
    let card = style
        .box_()
        .child(
            div()
                .flex()
                .justify_between()
                .child(name.to_owned())
                .when(total > 0, |row| {
                    row.child(style.muted(format!(
                        "{:.0} {}",
                        total as f64 / MIB,
                        style.t("MiB", "МиБ")
                    )))
                }),
        )
        .when(!show_recommendations, |card| {
            card.children(installation_paths())
        })
        .when(desktop.settings.cloud_speech.is_none(), |card| {
            card.child(style.control(
                cx,
                "local-model-options",
                match (show_recommendations, options_open) {
                    (true, false) => {
                        style.t("Show all model variants", "Показать все варианты моделей")
                    }
                    (true, true) => style.t("Show fewer models", "Свернуть список моделей"),
                    (false, false) => style.t("Choose local model", "Выбрать локальную модель"),
                    (false, true) => style.t("Close model choices", "Скрыть список моделей"),
                },
                false,
                SetupWindow::toggle_local_model_options,
            ))
            .when(show_recommendations || options_open, |card| {
                card.child(render_local_model_choices(
                    selected,
                    options_open,
                    show_recommendations,
                    accessibility.filter(|_| show_recommendations),
                    style,
                    cx,
                ))
            })
        })
        .when(show_recommendations, |card| {
            card.children(installation_paths())
        });
    if !matches_selection {
        return card.child(style.setup_control(
            cx,
            accessibility,
            AccessibilityTarget::VerifyModel,
            "verify-new-local-model",
            style.t("Check selected model", "Проверить выбранную модель"),
            true,
        ));
    }
    match &prepared.state {
        ModelState::Checking => card.child(style.model_status(
            accessibility,
            style.t("Verifying downloaded model…", "Проверяем модель…"),
        )),
        ModelState::Ready => card.child(style.model_status(
            accessibility,
            style.t("Verified local model", "Локальная модель проверена"),
        )),
        ModelState::WhisperUnlinked => card.child(style.model_status(
            accessibility,
            style.t(
                "Whisper is unavailable in this build. Choose Parakeet or a cloud connection.",
                "Whisper недоступен в этой сборке. Выберите Parakeet или облачное подключение.",
            ),
        )),
        ModelState::Downloading => {
            let cancel_requested = prepared
                .cancel
                .as_ref()
                .is_some_and(|cancel| cancel.load(super::Ordering::Acquire));
            let progress = format!(
                "{} {:.0} / {:.0} {}",
                style.t("Downloaded", "Загружено"),
                current as f64 / MIB,
                total as f64 / MIB,
                style.t("MiB", "МиБ"),
            );
            card.child(style.model_status(accessibility, progress))
                .when(!cancel_requested, |card| {
                    card.child(style.setup_control(
                        cx,
                        accessibility,
                        AccessibilityTarget::CancelModel,
                        "cancel-download",
                        style.t("Cancel", "Отменить"),
                        false,
                    ))
                })
                .when(cancel_requested, |card| {
                    card.child(style.muted(style.t("Cancelling…", "Отменяем загрузку…")))
                })
        }
        ModelState::DownloadNeeded => card.child(style.setup_control(
            cx,
            accessibility,
            AccessibilityTarget::DownloadModel,
            "download",
            style.t(
                "Download or resume model",
                "Загрузить или продолжить загрузку",
            ),
            true,
        )),
        ModelState::Failed(error) => {
            let status = style.model_status(accessibility, error.clone());
            card.child(status).when(installation.is_some(), |card| {
                card.child(style.setup_control(
                    cx,
                    accessibility,
                    AccessibilityTarget::RetryModel,
                    "retry-download",
                    style.t("Retry model preparation", "Повторить подготовку модели"),
                    true,
                ))
            })
        }
    }
}

fn render_local_model_choices(
    selected: &DesktopLocalSpeechModel,
    show_all: bool,
    show_fast_label: bool,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let parakeet = style.t(
        "Parakeet TDT v3 · Recommended",
        "Parakeet TDT v3 · Рекомендуется",
    );
    let choices = div().flex().flex_col().gap_2().child(
        style
            .control(
                cx,
                "select-local-parakeet",
                parakeet,
                matches!(selected, DesktopLocalSpeechModel::Parakeet),
                |view, cx| view.choose_local_model(DesktopLocalSpeechModel::Parakeet, cx),
            )
            .when_some(accessibility, |button, frame| {
                button.relative().child(frame.marker(
                    AccessibilityTarget::ChooseLocalParakeet,
                    parakeet.to_owned(),
                    None,
                ))
            }),
    );
    if !WHISPER_ENGINE_LINKED {
        return choices.child(style.muted(style.t(
            "Whisper is unavailable in this build.",
            "Whisper недоступен в этой сборке.",
        )));
    }
    let Ok(models) = whisper_models() else {
        return choices.child(style.muted(style.t(
            "The bundled Whisper catalog is unavailable.",
            "Каталог моделей Whisper недоступен.",
        )));
    };
    choices
        .child(style.muted(style.t("Multilingual Whisper", "Многоязычный Whisper")))
        .children(models.iter().enumerate().filter_map(|(index, model)| {
            if !show_whisper_model(model, selected, show_all) {
                return None;
            }
            let manifest = model.manifest();
            let selection = DesktopLocalSpeechModel::Whisper {
                model_id: manifest.id.clone(),
            };
            let (target, profile_label) = if model.is_quality_recommendation() {
                (
                    Some(AccessibilityTarget::ChooseLocalWhisperQuality),
                    Some(style.t("Quality profile", "Профиль качества")),
                )
            } else if model.is_fast_recommendation() {
                (
                    Some(AccessibilityTarget::ChooseLocalWhisperFast),
                    show_fast_label
                        .then(|| style.t("Faster Whisper option", "Быстрый вариант Whisper")),
                )
            } else {
                (None, None)
            };
            let model_name = profile_label.map_or_else(
                || manifest.id.clone(),
                |profile| format!("{} · {profile}", manifest.id),
            );
            let label = format!(
                "{model_name} · {:.0} {}",
                manifest.bytes as f64 / (1024.0 * 1024.0),
                style.t("MiB", "МиБ"),
            );
            Some(
                style
                    .control(
                        cx,
                        ("select-local-whisper", index),
                        label.clone(),
                        selected == &selection,
                        move |view, cx| {
                            view.choose_local_model(selection.clone(), cx);
                        },
                    )
                    .when_some(accessibility.zip(target), |button, (frame, target)| {
                        button.relative().child(frame.marker(target, label, None))
                    }),
            )
        }))
}

fn show_whisper_model(
    model: &WhisperModel,
    selected: &DesktopLocalSpeechModel,
    show_all: bool,
) -> bool {
    show_all
        || model.is_fast_recommendation()
        || model.is_quality_recommendation()
        || matches!(selected, DesktopLocalSpeechModel::Whisper { model_id } if model_id == &model.manifest().id)
}

#[cfg(test)]
mod local_model_choice_tests {
    use super::*;

    #[test]
    fn preparation_shows_pinned_recommendations_and_keeps_a_custom_selection() {
        let models = whisper_models().unwrap();
        let choices = |selected, show_all| {
            models
                .iter()
                .filter(|model| show_whisper_model(model, selected, show_all))
                .map(|model| model.manifest().id.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            choices(&DesktopLocalSpeechModel::Parakeet, false),
            ["whisper-base-q5_1", "whisper-large-v3-turbo"]
        );
        let selected = DesktopLocalSpeechModel::Whisper {
            model_id: "whisper-small-q5_1".into(),
        };
        assert_eq!(
            choices(&selected, false),
            [
                "whisper-base-q5_1",
                "whisper-small-q5_1",
                "whisper-large-v3-turbo"
            ]
        );
        assert_eq!(choices(&selected, true).len(), models.len());
    }
}

fn render_sources(
    desktop: &Desktop,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let audio = &desktop.settings.preferences.audio;
    let off = style.t("Off", "Выкл.");
    let default = style.t("Windows default", "По умолчанию в Windows");
    let mic = if audio.microphone_enabled {
        match audio.microphone_device_uid.as_deref() {
            Some(id) => desktop
                .microphones
                .iter()
                .find(|device| device.id == id)
                .map_or(
                    style.t(
                        "Selected device unavailable",
                        "Выбранное устройство недоступно",
                    ),
                    |device| device.name.as_str(),
                ),
            None => default,
        }
    } else {
        off
    };
    let application = match (audio.system_audio_enabled, audio.system_scope) {
        (false, _) => off,
        (true, SystemAudioScope::AllSystemAudio) => {
            style.t("All system audio", "Весь системный звук")
        }
        (true, SystemAudioScope::Application) => audio
            .application_bundle_id
            .as_deref()
            .and_then(|id| desktop.applications.iter().find(|app| app.id == id))
            .map_or(
                style.t(
                    "Selected application unavailable",
                    "Выбранное приложение недоступно",
                ),
                |app| app.name.as_str(),
            ),
    };

    let mut card = style
        .box_()
        .child(style.choice_control(
            cx,
            accessibility,
            "choose-mic",
            format!("{} · {mic}", style.source_name(AudioSource::LocalUser)),
            false,
            AccessibilityChoice::Audio(AudioChoice::Toggle(
                SourceChooser::Microphone,
                desktop.chooser,
            )),
        ))
        .child(style.choice_control(
            cx,
            accessibility,
            "choose-app",
            format!(
                "{} · {application}",
                style.source_name(AudioSource::SystemAudio)
            ),
            false,
            AccessibilityChoice::Audio(AudioChoice::Toggle(
                SourceChooser::Application,
                desktop.chooser,
            )),
        ));

    if let Some(chooser) = desktop.chooser {
        card = match chooser {
            SourceChooser::Microphone => card
                .child(style.choice_control(
                    cx,
                    accessibility,
                    "mic-off",
                    off,
                    false,
                    AccessibilityChoice::Audio(AudioChoice::MicrophoneOff),
                ))
                .child(style.choice_control(
                    cx,
                    accessibility,
                    "mic-default",
                    default,
                    false,
                    AccessibilityChoice::Audio(AudioChoice::DefaultMicrophone),
                ))
                .children(desktop.microphones.iter().map(|device| {
                    let id = device.id.clone();
                    style.choice_control(
                        cx,
                        accessibility,
                        SharedString::from(format!("mic-device:{id}")),
                        device.name.clone(),
                        false,
                        AccessibilityChoice::Audio(AudioChoice::Device(id)),
                    )
                })),
            SourceChooser::Application => card
                .child(style.choice_control(
                    cx,
                    accessibility,
                    "loopback-off",
                    off,
                    false,
                    AccessibilityChoice::Audio(AudioChoice::ComputerAudioOff),
                ))
                .child(style.choice_control(
                    cx,
                    accessibility,
                    "loopback-all",
                    style.t("All system audio", "Весь системный звук"),
                    false,
                    AccessibilityChoice::Audio(AudioChoice::AllComputerAudio),
                ))
                .children(desktop.applications.iter().map(|app| {
                    let id = app.id.clone();
                    let label = if desktop
                        .applications
                        .iter()
                        .filter(|source| source.name.eq_ignore_ascii_case(&app.name))
                        .count()
                        > 1
                    {
                        id.clone()
                    } else {
                        app.name.clone()
                    };
                    style.choice_control(
                        cx,
                        accessibility,
                        SharedString::from(format!("audio-app:{id}")),
                        label,
                        false,
                        AccessibilityChoice::Audio(AudioChoice::Application(id)),
                    )
                })),
        };
        card = if desktop.sources_busy {
            card.child(style.muted(style.t("Looking for sources…", "Ищем источники звука…")))
        } else {
            card.child(style.choice_control(
                cx,
                accessibility,
                "refresh-sources",
                style.t("Refresh sources", "Обновить список"),
                false,
                AccessibilityChoice::Audio(AudioChoice::Refresh(chooser)),
            ))
        };
    }
    card
}

fn elapsed_label(status: &SessionStatusSlice) -> String {
    let elapsed = status.elapsed_seconds.max(0.0) as u64;
    format!("{:02}:{:02}", elapsed / 60, elapsed % 60)
}

fn configured_hint_label(desktop: &Desktop, style: Style) -> String {
    let choice = desktop.meeting.as_ref().map_or_else(
        || hotkey::configured_hint(&desktop.settings),
        |live| live.hotkey_chord,
    );
    match choice {
        None => style.t("Off", "Выкл.").into(),
        Some(chord) => hotkey::label(chord).unwrap_or_else(|| {
            style
                .t("Unsupported shortcut", "Неподдерживаемое сочетание")
                .into()
        }),
    }
}

fn hint_issue_message(issue: HintShortcutIssue, style: Style) -> &'static str {
    match issue {
        HintShortcutIssue::Unsupported => style.t(
            "This shortcut is unavailable on Windows. Choose one of the supported combinations.",
            "Это сочетание недоступно в Windows. Выберите одно из поддерживаемых сочетаний.",
        ),
        HintShortcutIssue::InUse => style.t(
            "Windows reports that this shortcut is already in use. Choose another combination or use the Hint button.",
            "Windows сообщает, что сочетание уже занято. Выберите другое или нажмите «Подсказать».",
        ),
        HintShortcutIssue::Unavailable => style.t(
            "Windows could not activate the shortcut. Retry or use the Hint button.",
            "Не удалось включить сочетание в Windows. Повторите попытку или нажмите «Подсказать».",
        ),
        HintShortcutIssue::AlreadyAssigned => style.t(
            "This shortcut is assigned to another Freely action. Choose another combination.",
            "Это сочетание назначено другому действию Freely. Выберите другое.",
        ),
        HintShortcutIssue::SettingsChanged => style.t(
            "The saved shortcut changed. Reopen these settings before saving.",
            "Сохранённое сочетание изменилось. Откройте настройки заново.",
        ),
        HintShortcutIssue::SaveFailed => style.t(
            "Could not save the shortcut. Review the settings and try again.",
            "Не удалось сохранить сочетание. Проверьте настройки и повторите попытку.",
        ),
    }
}

fn render_hint_shortcut_editor(
    desktop: &Desktop,
    editor: &HintShortcutEditor,
    translucent_backdrop: bool,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let current = editor
        .choice
        .and_then(hotkey::label)
        .unwrap_or_else(|| style.t("Off", "Выкл.").to_owned());
    let active_issue = desktop.meeting.as_ref().and_then(|live| live.hotkey_issue);
    let mut status = format!(
        "{} · {current}",
        style.t("Hint shortcut", "Клавиши подсказки")
    );
    if let Some(issue) = editor.issue.or(active_issue) {
        status.push_str(" · ");
        status.push_str(hint_issue_message(issue, style));
    }
    style
        .box_()
        .child(
            div()
                .text_xl()
                .font_weight(FontWeight::SEMIBOLD)
                .child(style.t("Interface and shortcuts", "Интерфейс и клавиши")),
        )
        .child(
            style
                .muted(status.clone())
                .when_some(accessibility, |row, frame| {
                    row.relative().child(frame.marker(
                        AccessibilityTarget::ShortcutStatus,
                        status,
                        None,
                    ))
                }),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .children(hotkey::choices().enumerate().filter_map(|(index, chord)| {
                    Some(style.setup_control(
                        cx,
                        accessibility,
                        AccessibilityTarget::shortcut_target(index)?,
                        ("hint-shortcut-choice", index),
                        &hotkey::label(chord)?,
                        editor.choice == Some(chord),
                    ))
                })),
        )
        .child(style.setup_control(
            cx,
            accessibility,
            AccessibilityTarget::DisableShortcut,
            "hint-shortcut-disabled",
            style.t("Disable shortcut", "Отключить сочетание"),
            editor.choice.is_none(),
        ))
        .child(render_backdrop_controls(
            translucent_backdrop,
            desktop.settings.preferences.overlay.opacity,
            accessibility,
            style,
            cx,
        ))
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .child(style.setup_control(
                    cx,
                    accessibility,
                    AccessibilityTarget::CloseShortcuts,
                    "cancel-hint-shortcut",
                    style.t("Back", "Назад"),
                    false,
                ))
                .child(style.setup_control(
                    cx,
                    accessibility,
                    AccessibilityTarget::SaveShortcut,
                    "save-hint-shortcut",
                    style.t("Save shortcut", "Сохранить сочетание"),
                    true,
                )),
        )
}

fn render_backdrop_controls(
    available: bool,
    opacity: f64,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let label = style.t("Panel background opacity", "Непрозрачность фона панели");
    let section = div()
        .flex()
        .flex_col()
        .gap_2()
        .child(div().font_weight(FontWeight::SEMIBOLD).child(label));
    let status = if !available {
        style
            .t(
                "The current Windows renderer uses a solid background.",
                "Текущий режим отрисовки Windows использует сплошной фон.",
            )
            .to_owned()
    } else {
        let mut value = format!(
            "{} · {:.0}%",
            style.t("Saved opacity", "Сохранённая непрозрачность"),
            opacity * 100.0,
        );
        if style.contrast.is_some() {
            value.push_str(" · ");
            value.push_str(style.t(
                "The current Windows contrast theme uses a solid background.",
                "Текущая контрастная тема Windows использует сплошной фон.",
            ));
        }
        value
    };
    section
        .child(
            style
                .muted(status.clone())
                .when_some(accessibility, |row, frame| {
                    row.relative().child(frame.marker(
                        AccessibilityTarget::OpacityStatus,
                        status,
                        None,
                    ))
                }),
        )
        .when(available, |section| {
            section.child(
                div().flex().gap_2().children(
                    OPACITIES
                        .into_iter()
                        .zip(AccessibilityTarget::OPACITY_TARGETS)
                        .map(|(percent, target)| {
                            style.setup_control(
                                cx,
                                accessibility,
                                target,
                                ("backdrop-opacity", usize::from(percent)),
                                &format!("{percent}%"),
                                opacity == f64::from(percent) / 100.0,
                            )
                        }),
                ),
            )
        })
}

fn hint_label(live: &LiveMeeting, style: Style) -> String {
    let action = style.t("Hint", "Подсказать");
    if live.hotkey.is_some() {
        if let Some(chord) = live.hotkey_chord.and_then(hotkey::label) {
            return format!("{action} · {chord}");
        }
    }
    action.into()
}

fn render_compact_meeting(
    live: &LiveMeeting,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let status = &live.status;
    let phase = if live.cloud_speech_revocation_pending {
        style
            .t("Stopping cloud audio…", "Останавливаем отправку звука…")
            .to_owned()
    } else if live.cloud_speech_revoked {
        format!(
            "{} · {}",
            style.t("Cloud audio stopped", "Отправка звука остановлена"),
            style.meeting_phase(status),
        )
    } else if live.cloud_speech_active {
        format!(
            "{} · {}",
            style.t("Cloud transcription", "Облачная расшифровка"),
            style.meeting_phase(status),
        )
    } else {
        style.meeting_phase(status).to_owned()
    };
    let (mic_status, _) = style.source_activity(status, AudioSource::LocalUser);
    let (computer_status, _) = style.source_activity(status, AudioSource::SystemAudio);
    let microphone = format!(
        "{} · {mic_status}",
        style.source_name(AudioSource::LocalUser)
    );
    let computer_label = live
        .system_audio_name
        .as_deref()
        .unwrap_or_else(|| style.t("PC audio", "Звук ПК"));
    let elapsed = elapsed_label(status);
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_weight(FontWeight::SEMIBOLD)
                        .relative()
                        .when_some(accessibility, |status, frame| {
                            status.child(frame.marker(
                                AccessibilityTarget::Status,
                                style.t("Meeting status", "Статус встречи").into(),
                                Some(phase.clone()),
                            ))
                        })
                        .child(phase),
                )
                .child(div().flex_none().child(elapsed.clone()).when_some(
                    accessibility,
                    |timer, frame| {
                        timer.relative().child(frame.marker(
                            AccessibilityTarget::CompactElapsedTime,
                            style.t("Elapsed time", "Время встречи").into(),
                            Some(elapsed),
                        ))
                    },
                )),
        )
        .when(live.screen_control.automatic(), |bar| {
            bar.child(style.muted(style.t("Screen context · Automatic", "Контекст экрана · Авто")))
        })
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_3()
                .child(style.muted(microphone.clone()).flex_none().when_some(
                    accessibility,
                    |source, frame| {
                        source.relative().child(frame.marker(
                            AccessibilityTarget::CompactMicrophone,
                            microphone,
                            None,
                        ))
                    },
                ))
                .child(
                    div()
                        .flex()
                        .min_w_0()
                        .gap_1()
                        .child(style.muted(computer_label.to_owned()).min_w_0().truncate())
                        .child(style.muted(format!("· {computer_status}")).flex_none())
                        .when_some(accessibility, |source, frame| {
                            source.relative().child(frame.marker(
                                AccessibilityTarget::CompactComputerAudio,
                                style.source_name(AudioSource::SystemAudio).into(),
                                Some(format!("{computer_label} · {computer_status}")),
                            ))
                        }),
                ),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .text_sm()
                .when(
                    live.has_answers
                        && matches!(
                            status.phase,
                            SessionPhase::Running | SessionPhase::Recovering
                        ),
                    |actions| {
                        let label = hint_label(live, style);
                        actions.child(
                            style
                                .window_control(
                                    cx,
                                    "compact-hint",
                                    label.clone(),
                                    true,
                                    SetupWindow::show_hint,
                                )
                                .relative()
                                .when_some(accessibility, |button, frame| {
                                    button.child(frame.marker(
                                        AccessibilityTarget::Hint,
                                        label,
                                        None,
                                    ))
                                }),
                        )
                    },
                )
                .when_some(live.hotkey_issue, |actions, issue| {
                    actions.child(style.setup_control(
                        cx,
                        accessibility,
                        AccessibilityTarget::OpenShortcuts,
                        "compact-hint-conflict",
                        if issue == HintShortcutIssue::InUse {
                            style.t("Shortcut in use", "Клавиши заняты")
                        } else {
                            style.t("Shortcut unavailable", "Клавиши недоступны")
                        },
                        false,
                    ))
                })
                .child(style.meeting_panel_button(
                    cx,
                    accessibility,
                    AccessibilityTarget::ExpandMeeting,
                    "expand-meeting",
                    style.t("Expand", "Развернуть"),
                    false,
                ))
                .when(live.can_revoke_cloud_speech(), |actions| {
                    let label = style.t("Stop cloud audio", "Отключить облако");
                    actions.child(
                        style
                            .control(
                                cx,
                                "compact-revoke-cloud-speech",
                                label,
                                false,
                                SetupWindow::revoke_cloud_speech,
                            )
                            .when_some(accessibility, |button, frame| {
                                button.relative().child(frame.marker(
                                    AccessibilityTarget::RevokeCloudSpeech,
                                    label.into(),
                                    None,
                                ))
                            }),
                    )
                })
                .child(style.meeting_panel_button(
                    cx,
                    accessibility,
                    AccessibilityTarget::OfferEndMeeting,
                    "compact-end",
                    style.t("End", "Завершить"),
                    false,
                )),
        )
}

fn render_answer_language(
    owner: AnswerLanguageOwner,
    saved: &str,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let current = match saved {
        "English" => style.t("English", "Английский"),
        "Russian" => style.t("Russian", "Русский"),
        other => other,
    };
    let label = format!(
        "{} · {current}",
        style.t(
            "Answer language for the next meeting",
            "Язык ответов на следующей встрече"
        ),
    );
    let choices = [
        (
            AccessibilityTarget::NextAnswerLanguageEnglish,
            "next-answer-language-english",
            style.t("English", "Английский"),
            style.t(
                "Answer in English next meeting",
                "Отвечать на английском на следующей встрече",
            ),
        ),
        (
            AccessibilityTarget::NextAnswerLanguageRussian,
            "next-answer-language-russian",
            style.t("Russian", "Русский"),
            style.t(
                "Answer in Russian next meeting",
                "Отвечать на русском на следующей встрече",
            ),
        ),
    ];
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_2()
        .child(
            style
                .muted(label.clone())
                .when_some(accessibility, |row, frame| {
                    row.relative().child(frame.marker(
                        AccessibilityTarget::NextAnswerLanguageStatus,
                        label,
                        None,
                    ))
                }),
        )
        .children(choices.into_iter().filter_map(|(target, id, name, label)| {
            let selected = target.next_answer_language()?;
            let expected = saved.to_owned();
            Some(
                style
                    .window_control(cx, id, name, selected == saved, move |view, window, cx| {
                        view.choose_answer_language(owner, &expected, selected, window, cx);
                    })
                    .when_some(accessibility, |button, frame| {
                        button
                            .relative()
                            .child(frame.marker(target, label.into(), None))
                    }),
            )
        }))
}

fn render_meeting(
    live: &LiveMeeting,
    view: &SetupWindow,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    if live.confirm_end {
        return render_end_confirmation(live, accessibility, style, cx);
    }
    let status = &live.status;
    let cloud_status = if live.cloud_speech_revoked {
        Some(style.t(
            "Cloud audio stopped. Start a new meeting to share audio again.",
            "Отправка звука остановлена. Чтобы снова отправлять звук, начните новую встречу.",
        ))
    } else if live.cloud_speech_revocation_pending {
        Some(style.t("Stopping cloud audio…", "Останавливаем отправку звука…"))
    } else {
        None
    };
    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_xl()
                        .font_weight(FontWeight::SEMIBOLD)
                        .relative()
                        .when_some(accessibility, |phase, frame| {
                            phase.child(frame.marker(
                                AccessibilityTarget::Status,
                                style.t("Meeting status", "Статус встречи").into(),
                                Some(style.meeting_phase(status).into()),
                            ))
                        })
                        .child(style.meeting_phase(status)),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(elapsed_label(status))
                        .when(!live.saving, |actions| {
                            actions.child(style.meeting_panel_button(
                                cx,
                                accessibility,
                                AccessibilityTarget::CollapseMeeting,
                                "collapse-meeting",
                                style.t("Collapse", "Свернуть"),
                                false,
                            ))
                        }),
                ),
        )
        .when(can_present(status), |panel| {
            panel.child(presentation::render_controls(
                live,
                style,
                accessibility,
                cx,
            ))
        })
        .when(screen_context::active(status.phase), |panel| {
            panel.child(screen_context::render(live, style, accessibility, cx))
        })
        .when_some(cloud_status, |panel, label| {
            panel.child(style.muted(label).when_some(accessibility, |row, frame| {
                row.relative().child(frame.marker(
                    AccessibilityTarget::CloudSpeechStatus,
                    label.into(),
                    None,
                ))
            }))
        })
        .when(live.can_revoke_cloud_speech(), |panel| {
            let label = style.t("Stop sending audio", "Остановить отправку звука");
            panel.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(style.muted(style.t("Cloud transcription", "Облачная расшифровка")))
                    .child(
                        style
                            .control(
                                cx,
                                "revoke-cloud-speech",
                                label,
                                false,
                                SetupWindow::revoke_cloud_speech,
                            )
                            .when_some(accessibility, |button, frame| {
                                button.relative().child(frame.marker(
                                    AccessibilityTarget::RevokeCloudSpeech,
                                    label.into(),
                                    None,
                                ))
                            }),
                    ),
            )
        })
        .child(render_answer(live, accessibility, style, cx))
        .when(view.can_open_meeting_actions(), |panel| {
            panel.child(style.actions_button(cx))
        })
        .when_some(view.next_answer_language(), |panel, (session, saved)| {
            panel.child(render_answer_language(
                AnswerLanguageOwner::Meeting(session),
                saved,
                accessibility,
                style,
                cx,
            ))
        })
        .when_some(
            view.next_whisper_language(),
            |panel, (session, model, saved)| {
                panel.child(render_whisper_language(
                    saved,
                    Some((session, model)),
                    accessibility,
                    style,
                    cx,
                ))
            },
        )
        .when(!live.saving, |panel| match view.context_settings.as_ref() {
            Some(settings) => panel.child(context_settings::render(settings, style, cx)),
            None => panel.child(context_settings::entry(style, cx)),
        })
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_3()
                .children(AudioSource::ALL.into_iter().map(|source| {
                    let (activity, action) = style.source_activity(status, source);
                    let label = format!("{} · {activity}", style.source_name(source));
                    let target = match source {
                        AudioSource::LocalUser => AccessibilityTarget::CompactMicrophone,
                        AudioSource::SystemAudio => AccessibilityTarget::CompactComputerAudio,
                    };
                    div()
                        .flex()
                        .flex_col()
                        .child(
                            style
                                .muted(label.clone())
                                .when_some(accessibility, |row, frame| {
                                    row.relative().child(frame.marker(target, label, None))
                                }),
                        )
                        .when_some(action, |status, action| status.child(style.muted(action)))
                })),
        )
        .when_some(status.error.clone(), |element, error| {
            element.child(style.muted(error))
        })
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .when_some(
                    status.session_id.zip(live.pause_control_phase()),
                    |actions, (session, phase)| {
                        let (target, label) = if phase == SessionPhase::Paused {
                            (
                                AccessibilityTarget::ResumeMeeting,
                                style.t("Resume", "Продолжить"),
                            )
                        } else {
                            (AccessibilityTarget::PauseMeeting, style.t("Pause", "Пауза"))
                        };
                        let revision = status.interruption_revision;
                        actions.child(
                            style
                                .window_control(
                                    cx,
                                    "pause",
                                    label,
                                    false,
                                    move |view, window, _| {
                                        view.invoke_meeting_audio(session, phase, revision, window);
                                    },
                                )
                                .when_some(accessibility, |button, frame| {
                                    button.relative().child(frame.marker(
                                        target,
                                        label.into(),
                                        None,
                                    ))
                                }),
                        )
                    },
                )
                .children(AudioSource::ALL.into_iter().filter_map(|source| {
                    let session_id = live.status.session_id?;
                    let revision = live.status.interruption_revision;
                    let action = live.source_action(source)?;
                    let (id, label, target) = match (source, action) {
                        (AudioSource::LocalUser, SourceAction::Pause) => (
                            "pause-microphone",
                            style.t("Pause microphone", "Приостановить микрофон"),
                            AccessibilityTarget::MicrophoneControl,
                        ),
                        (AudioSource::SystemAudio, SourceAction::Pause) => (
                            "pause-system-audio",
                            style.t("Pause computer audio", "Приостановить звук компьютера"),
                            AccessibilityTarget::ComputerAudioControl,
                        ),
                        (AudioSource::LocalUser, SourceAction::Resume | SourceAction::Retry) => (
                            "resume-microphone",
                            style.t("Resume microphone", "Возобновить микрофон"),
                            AccessibilityTarget::MicrophoneControl,
                        ),
                        (AudioSource::SystemAudio, SourceAction::Resume | SourceAction::Retry) => (
                            "resume-system-audio",
                            style.t("Resume computer audio", "Возобновить звук компьютера"),
                            AccessibilityTarget::ComputerAudioControl,
                        ),
                    };
                    Some(
                        style
                            .control(cx, id, label, false, move |view, _| {
                                view.control_source(session_id, source, action, revision);
                            })
                            .when_some(accessibility, |button, frame| {
                                button
                                    .relative()
                                    .child(frame.marker(target, label.into(), None))
                            }),
                    )
                }))
                .when(
                    !live.saving && live.can_export(super::MeetingFile::Transcript),
                    |actions| {
                        actions.child(style.meeting_panel_button(
                            cx,
                            accessibility,
                            AccessibilityTarget::SaveTranscript,
                            "save-transcript",
                            style.t("Save transcript", "Сохранить транскрипт"),
                            false,
                        ))
                    },
                )
                .child(style.meeting_panel_button(
                    cx,
                    accessibility,
                    AccessibilityTarget::OfferEndMeeting,
                    "end",
                    style.t("End meeting", "Завершить встречу"),
                    true,
                )),
        )
        .child(
            style
                .box_()
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(style.t("Transcript", "Транскрипт")),
                        )
                        .when(
                            live.can_jump_to_latest() && live.transcript_selection.is_none(),
                            |row| {
                                row.child(style.meeting_panel_button(
                                    cx,
                                    accessibility,
                                    AccessibilityTarget::SelectTranscript,
                                    "select-transcript",
                                    style.t("Select retained text", "Выделить сохранённый текст"),
                                    false,
                                ))
                            },
                        )
                        .when(live.can_jump_to_latest(), |row| {
                            row.child(style.meeting_panel_button(
                                cx,
                                accessibility,
                                AccessibilityTarget::JumpToLatest,
                                "jump-to-latest",
                                style.t("Jump to latest", "К последней реплике"),
                                false,
                            ))
                        }),
                )
                .when_some(live.transcript_selection.as_ref(), |card, selection| {
                    let label = style.t(
                        "Selection · Jump to latest to return to live text",
                        "Выделение · «К последней реплике» вернёт текущий текст",
                    );
                    card.child(style.muted(label)).child(
                        div()
                            .id("transcript-selection")
                            .child(selection.clone())
                            .when_some(accessibility, |row, frame| {
                                row.relative().child(frame.marker(
                                    AccessibilityTarget::Transcript,
                                    label.into(),
                                    Some(selection.read(cx).value().into()),
                                ))
                            }),
                    )
                })
                .when(live.transcript_selection.is_none(), |card| {
                    card.when(!live.can_export(super::MeetingFile::Transcript), |card| {
                        card.child(style.muted(style.t("Waiting for speech…", "Ожидаем речь…")))
                    })
                    .when(live.transcript.context_limited, |card| {
                        card.child(style.muted(style.t(
                            "Older conversation may have been evicted.",
                            "Часть предыдущих реплик могла быть удалена.",
                        )))
                    })
                    .children(panel_entries(&live.transcript).map(|entry| {
                        let label = entry.label(style.language);
                        let title = style.t("Transcript", "Транскрипт");
                        let Entry::Speech(segment) = entry else {
                            return style
                                .muted(label.clone())
                                .when_some(accessibility, |row, frame| {
                                    row.relative().child(frame.marker(
                                        AccessibilityTarget::Transcript,
                                        title.into(),
                                        Some(label),
                                    ))
                                })
                                .into_any_element();
                        };
                        let scene = (!segment.text.is_empty()).then_some(TextScene::Transcript {
                            segment_id: segment.id.raw_value(),
                            revision: segment.revision,
                            final_text: segment.finality == TranscriptFinality::Final,
                        });
                        div()
                            .id(SharedString::from(segment.id.raw_value().to_string()))
                            .child(style.muted(label.clone()))
                            .child(
                                div()
                                    .when(segment.finality == TranscriptFinality::Partial, |line| {
                                        line.text_color(rgb(style.muted))
                                    })
                                    .child(scene_trace::observe(segment.text.clone(), scene)),
                            )
                            .when_some(accessibility, |row, frame| {
                                row.relative().child(frame.marker(
                                    AccessibilityTarget::Transcript,
                                    title.into(),
                                    Some(format!("{label}\n{}", segment.text)),
                                ))
                            })
                            .into_any_element()
                    }))
                }),
        )
}

fn render_end_confirmation(
    live: &LiveMeeting,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let card = style.box_().child(
        div()
            .text_xl()
            .font_weight(FontWeight::SEMIBOLD)
            .child(style.t("End meeting", "Завершить встречу")),
    );
    if live.saving {
        let saving = style.t("Saving the meeting file…", "Сохраняем файл встречи…");
        return card.child(style.window_feedback(saving, accessibility));
    }
    let choices = [
        (
            AccessibilityTarget::EndSaveTranscriptText,
            style.t("Save transcript as TXT", "Сохранить транскрипт в TXT"),
        ),
        (
            AccessibilityTarget::EndSaveTranscriptMarkdown,
            style.t(
                "Save transcript as Markdown",
                "Сохранить транскрипт в Markdown",
            ),
        ),
        (
            AccessibilityTarget::EndSaveSummaryText,
            style.t("Save summary as TXT", "Сохранить итоги в TXT"),
        ),
        (
            AccessibilityTarget::EndSaveSummaryMarkdown,
            style.t("Save summary as Markdown", "Сохранить итоги в Markdown"),
        ),
    ];
    let end = style.t("End without saving", "Завершить без сохранения");
    let stay = style.t("Continue meeting", "Продолжить встречу");
    card.children(
        choices
            .into_iter()
            .enumerate()
            .filter_map(|(index, (target, label))| {
                let (kind, markdown) = target.meeting_export()?;
                live.can_export(kind).then(|| {
                    style
                        .control(cx, ("end-export", index), label, false, move |view, cx| {
                            view.save_meeting_file(kind, markdown, true, cx);
                        })
                        .when_some(accessibility, |button, frame| {
                            button
                                .relative()
                                .child(frame.marker(target, label.into(), None))
                        })
                })
            }),
    )
    .child(
        div()
            .flex()
            .flex_wrap()
            .gap_2()
            .child(
                style
                    .control(cx, "end-discard", end, true, SetupWindow::end_meeting)
                    .when_some(accessibility, |button, frame| {
                        button.relative().child(frame.marker(
                            AccessibilityTarget::EndWithoutSaving,
                            end.into(),
                            None,
                        ))
                    }),
            )
            .child(
                style
                    .window_control(
                        cx,
                        "end-continue",
                        stay,
                        false,
                        SetupWindow::continue_meeting,
                    )
                    .when_some(accessibility, |button, frame| {
                        button.relative().child(frame.marker(
                            AccessibilityTarget::ContinueMeeting,
                            stay.into(),
                            None,
                        ))
                    }),
            ),
    )
}

fn render_answer(
    live: &LiveMeeting,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let mut card = style.box_().child(
        div()
            .font_weight(FontWeight::SEMIBOLD)
            .child(style.t("Answer", "Ответ")),
    );
    if live.transcription_only {
        return card.child(transcription_status(
            style.t(
                "Transcription only for this meeting.",
                "На этой встрече только расшифровка.",
            ),
            accessibility,
            style,
        ));
    }
    if !live.has_answers {
        return card.child(style.muted(style.t(
            "Connect an answer model before the next meeting.",
            "Подключите модель ответов перед следующей встречей.",
        )));
    }
    card = card
        .when_some(live.hotkey_issue, |card, issue| {
            card.child(style.muted(hint_issue_message(issue, style)))
        })
        .child(style.setup_control(
            cx,
            accessibility,
            AccessibilityTarget::OpenShortcuts,
            "change-live-hint-shortcut",
            style.t("Interface and shortcuts", "Интерфейс и клавиши"),
            false,
        ));
    let can_ask = matches!(
        live.status.phase,
        SessionPhase::Running | SessionPhase::Recovering
    );
    if can_ask {
        let actions = [
            (QuickAction::Hint, style.t("Hint", "Подсказать")),
            (QuickAction::Say, style.t("What to say", "Что сказать")),
            (QuickAction::Clarify, style.t("Clarify", "Уточнить")),
            (
                QuickAction::Summary,
                style.t("Summary · 5 min", "Итоги · 5 мин"),
            ),
        ];
        card = card.child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .children(
                    actions
                        .into_iter()
                        .enumerate()
                        .map(|(index, (action, label))| {
                            let label = if action == QuickAction::Hint {
                                hint_label(live, style)
                            } else {
                                label.to_owned()
                            };
                            style
                                .control(
                                    cx,
                                    ("meeting-quick-action", index),
                                    label.clone(),
                                    action == QuickAction::Hint,
                                    move |view, cx| {
                                        view.request_quick_action(action, cx);
                                    },
                                )
                                .relative()
                                .when_some(accessibility, |button, frame| {
                                    button.child(frame.marker(action.into(), label, None))
                                })
                        }),
                ),
        );
    }
    if let Some(question) = &live.question {
        card = card
            .child(div().child(style.t("Your question", "Ваш вопрос")))
            .child(question.input.clone())
            .when(can_ask, |card| {
                card.child(
                    div()
                        .flex()
                        .items_center()
                        .flex_wrap()
                        .gap_2()
                        .child(style.control(
                            cx,
                            "submit-meeting-question",
                            style.t("Send question", "Отправить вопрос"),
                            true,
                            SetupWindow::submit_question,
                        ))
                        .child(style.muted(style.t(
                            "Enter to send · Shift+Enter for a new line",
                            "Enter отправляет · Shift+Enter добавляет строку",
                        ))),
                )
            });
    }
    let controls = answer_controls(live, accessibility, style, cx);
    let Some(answer) = live.answer.presentation.displayed() else {
        return card.when_some(controls, |card, controls| card.child(controls));
    };
    let presentation_output = completed_answer(&live.answer)
        .and_then(|_| live.presentation.status(cx))
        .filter(|output| output.ready && !output.shows_answer)
        .map(|output| output.id);
    let answer_identity = answer.identity;
    let frozen = live.answer.presentation.is_pinned().then(|| {
        let (en, ru) = freely_desktop::answer_actions::frozen_status(
            live.answer.controls.new_answer_available,
        );
        style.t(en, ru)
    });
    let state = match answer.lifecycle {
        AnswerLifecycle::Waiting => style.t("Waiting…", "Ожидание…"),
        AnswerLifecycle::Streaming => style.t("Generating…", "Генерируем…"),
        AnswerLifecycle::Completed => style.t("Complete", "Готово"),
        AnswerLifecycle::Interrupted => style.t("Interrupted", "Ответ прерван"),
        AnswerLifecycle::Cancelled => style.t("Stopped", "Остановлено"),
        AnswerLifecycle::Failed => style.t("Connection failed", "Ошибка подключения"),
    };
    card.child(style.muted(frozen.unwrap_or(state)))
        .when_some(
            live.answer_text
                .as_ref()
                .filter(|_| !answer.text.is_empty()),
            |card, field| {
                let text = scene_trace::observe(
                    field.clone(),
                    Some(TextScene::Answer {
                        generation_id: answer_identity.generation_id.raw_value(),
                        completed: answer.lifecycle == AnswerLifecycle::Completed,
                    }),
                );
                if let (Some(frame), Some(value)) = (accessibility, readable_answer_text(answer)) {
                    card.child(div().relative().child(text).child(frame.marker(
                        AccessibilityTarget::Answer,
                        frozen.unwrap_or_else(|| style.t("Answer", "Ответ")).into(),
                        Some(value.to_owned()),
                    )))
                } else {
                    card.child(text)
                }
            },
        )
        .when_some(answer.error.as_ref(), |card, error| {
            card.child(style.muted(error.user_action.clone()))
        })
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .children(AnswerAction::ALL.into_iter().filter_map(|action| {
                    let generation = live.answer_action(action)?;
                    let (english, russian) = action.name();
                    let label = style.t(english, russian);
                    let target = match action {
                        AnswerAction::Copy => AccessibilityTarget::CopyAnswer,
                        AnswerAction::Freeze => AccessibilityTarget::FreezeAnswer,
                        AnswerAction::Unfreeze => AccessibilityTarget::ThawAnswer,
                        AnswerAction::Detailed => AccessibilityTarget::DetailedAnswer,
                        AnswerAction::Clear => AccessibilityTarget::ClearAnswer,
                    };
                    Some(
                        style
                            .control(cx, action.id(), label, false, move |view, cx| {
                                view.perform_answer_action(action, generation, cx)
                            })
                            .when_some(accessibility, |button, frame| {
                                button
                                    .relative()
                                    .child(frame.marker(target, label.into(), None))
                            }),
                    )
                }))
                .when_some(presentation_output, |element, output_id| {
                    element.child(style.choice_control(
                        cx,
                        accessibility,
                        "approve-presentation-answer",
                        style.t(
                            "Show this answer in the presentation",
                            "Показать этот ответ",
                        ),
                        false,
                        AccessibilityChoice::Presentation(presentation::Action::Approve(
                            output_id,
                            answer_identity,
                        )),
                    ))
                }),
        )
        .when_some(controls, |card, controls| card.child(controls))
}

fn answer_controls(
    live: &LiveMeeting,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Option<Div> {
    let freely_app::AnswerControls { stop, retry, .. } = live.answer_controls();
    if stop.is_none() && retry.is_none() {
        return None;
    }
    Some(
        div()
            .flex()
            .flex_wrap()
            .gap_2()
            .when_some(stop, |controls, generation| {
                let label = style.t("Stop answer", "Остановить ответ");
                controls.child(
                    style
                        .control(cx, "answer-stop", label, false, move |view, cx| {
                            view.stop_answer(generation, cx)
                        })
                        .when_some(accessibility, |button, frame| {
                            button.relative().child(frame.marker(
                                AccessibilityTarget::StopAnswer,
                                label.into(),
                                None,
                            ))
                        }),
                )
            })
            .when_some(retry, |controls, retry| {
                let label = match retry {
                    AnswerRetry::Text(_) => style.t("Retry", "Повторить"),
                    AnswerRetry::Screen(_) => {
                        style.t("Retry with a new frame", "Повторить с новым кадром")
                    }
                };
                controls.child(
                    style
                        .window_control(
                            cx,
                            "answer-retry",
                            label,
                            false,
                            move |view, window, cx| view.repeat_answer(retry, window, cx),
                        )
                        .when_some(accessibility, |button, frame| {
                            button.relative().child(frame.marker(
                                AccessibilityTarget::RetryAnswer,
                                label.into(),
                                None,
                            ))
                        }),
                )
            }),
    )
}
