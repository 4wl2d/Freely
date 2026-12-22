//! Shared GPUI state and render routing for the primary panel and Settings.
//!
//! The same entity can render into two windows. Dispatch by window ID first.
//! Meeting commands and accessibility actions are sampled here and rechecked
//! in the runtime against the latest snapshot before crossing the host pipe.

mod actions;
pub(super) mod answer_models_settings;
pub(crate) mod api_answers;
mod audio;
pub(super) mod chatgpt_settings;
pub(super) mod cloud_speech_ui;
mod compact;
mod components;
mod copied;
pub(super) mod custom_answers;
mod diagnostics;
mod ending;
pub(super) mod grok_build_settings;
mod header;
mod hint_shortcut;
mod landscape;
pub(crate) mod local_answers;
mod meeting;
pub(super) mod meeting_context;
mod notices;
mod panel;
pub(super) mod presentation;
mod reading;
mod reading_selection;
mod restore;
pub(super) mod screen_context;
mod session;
mod settings;
mod settings_pages;
mod stopped;
#[cfg(test)]
pub(super) mod tests;
pub(crate) mod welcome;
pub(super) mod whisper_language;

use crate::appearance::{theme, PANEL_INSET};
use crate::native::meeting_accessibility::{Frame as AccessibilityFrame, MeetingAccessibility};
use crate::preparation::{page, Preparation};
use crate::Message;
use answer_models_settings::AnswerLanguageSettings;
use api_answers::ApiAnswers;
use chatgpt_settings::ChatGptSettingsPanel;
use cloud_speech_ui::CloudSpeechPanel;
use components::panel_surface;
pub(crate) use components::{meant, move_keyboard, navigate_tab, text};
pub(crate) use copied::Copied;
use custom_answers::CustomAnswers;
use diagnostics::Diagnostics;
pub(crate) use diagnostics::DiagnosticsOrigin;
use ending::EndConfirmation;
pub(crate) use ending::{EndChoice, EndChoiceEffect, EndKeep};
use freely_desktop::horizon::Trace;
use freely_desktop::updates::UpdateStatus;
use freely_mac_host::protocol::{
    DisplayShareRecovery, HintShortcutState, MeetingContextSettings, MeetingLanguage,
    PanelSnapshot, Route, SessionSnapshot,
};
use freely_storage::{
    ApiAnswerSettings, ChatGptPlanAnswerSettings, CloudSpeechSettings, CustomAnswerSettings,
    GrokBuildAnswerSettings, LocalAnswerSettings,
};
use gpui::{div, point, prelude::*, px, rgb, Context, Render, ScrollHandle, Window};
use grok_build_settings::GrokBuildSettingsPanel;
use hint_shortcut::HintShortcutPanel;
use local_answers::LocalAnswers;
pub(crate) use meeting::{HeardQuestion, MeetingFix};
use meeting_context::MeetingContextPanel;
pub(crate) use notices::{reload_copy, ChromeAction};
use objc2::rc::Weak;
use presentation::PresentationPicker;
use screen_context::ScreenPicker;
pub(crate) use session::{error_key, AnswerRequest, MeetingUiAction, ShownError};
pub(crate) use settings::{PanelOpacitySettings, SettingsSurface, TextSizeSettings};
use tokio::sync::mpsc::UnboundedSender;

pub(super) enum UpdateNotice {
    Checking,
    Finished(UpdateStatus),
    Failed,
}

#[derive(Default)]
pub(super) struct SavedSettings {
    pub hint_shortcut: Option<HintShortcutState>,
    pub meeting_context: Option<MeetingContextSettings>,
    pub answer_language: Option<String>,
    pub local_answer: Option<LocalAnswerSettings>,
    pub api_answer: Option<ApiAnswerSettings>,
    pub custom_answer: Option<CustomAnswerSettings>,
    pub chatgpt_answer: Option<ChatGptPlanAnswerSettings>,
    pub grok_build_answer: Option<GrokBuildAnswerSettings>,
    pub cloud_speech: Option<CloudSpeechSettings>,
}

pub struct PanelView {
    actions: Option<actions::Actions>,
    selection: Option<reading_selection::Selection>,
    pub(super) provider_fields: crate::native::provider_fields::ProviderFields,
    pub(crate) on_return: api_answers::editor::ReturnStep,
    pub(super) drag_header: crate::placement::DragHeader,
    pub(super) position_locked: bool,
    pub(super) capture_privacy: bool,
    pub(super) position_saving: bool,
    pub(super) position_error: bool,
    /// The native drag owns the mouse; hover help stays hidden meanwhile.
    pub(super) dragging: bool,
    /// Refresh settings was dismissed until the next Show.
    pub(super) reload_dismissed: bool,
    pub(super) accessibility: Option<Weak<MeetingAccessibility>>,
    pub(super) settings: Option<SettingsSurface>,
    pub(super) settings_error: bool,
    /// The Settings page last asked for, so Try again opens it rather than
    /// General.
    pub(super) settings_retry: Option<crate::settings_window::SettingsSection>,
    pub(super) display_share_recovery: DisplayShareRecovery,
    pub route: Route,
    pub session: SessionSnapshot,
    pub session_running: bool,
    kept_words: Option<notices::KeptWords>,
    copied: Option<(Copied, std::time::Instant)>,
    system_audio_seen: bool,
    no_sound: audio::NoSound,
    /// Who spoke when in this meeting, for the waterline.
    trace: Trace,
    /// The trace has something new since the panel was last drawn.
    trace_moved: bool,
    pub(super) compact_meeting: bool,
    pub(super) meeting_ui: session::MeetingUi,
    pub(super) page: meeting::Page,
    meeting_audio_revision: u64,
    audio_retry_revision: u64,
    pub probe_tick: Option<usize>,
    pub preparation: Option<Preparation>,
    pub(super) local_answers: Option<LocalAnswers>,
    pub(super) api_answers: Option<ApiAnswers>,
    pub(super) custom_answers: CustomAnswers,
    pub(super) chatgpt_settings: ChatGptSettingsPanel,
    pub(super) grok_build_settings: GrokBuildSettingsPanel,
    pub(super) cloud_speech: CloudSpeechPanel,
    pub(super) hint_shortcut: HintShortcutPanel,
    pub(super) panel_opacity: PanelOpacitySettings,
    pub(super) text_size: TextSizeSettings,
    pub(super) answer_language: AnswerLanguageSettings,
    pub(super) meeting_context: MeetingContextPanel,
    pub(super) update_notice: Option<UpdateNotice>,
    pub(super) screen_picker: ScreenPicker,
    pub(super) presentation_picker: PresentationPicker,
    end_confirmation: Option<EndConfirmation>,
    ending: ending::Ending,
    diagnostics: Diagnostics,
    scroll: ScrollHandle,
    /// How many lines the transcript has before those the session sent last.
    /// They stay while somebody reads further up.
    read_above: usize,
    pub(super) send: UnboundedSender<Message>,
}

impl PanelView {
    pub(crate) fn awaiting_save_receipt(&self) -> bool {
        self.custom_answers.awaiting_save_receipt()
            || self.cloud_speech.awaiting_save_receipt()
            || self
                .api_answers
                .as_ref()
                .is_some_and(ApiAnswers::awaiting_save_receipt)
            || self
                .local_answers
                .as_ref()
                .is_some_and(LocalAnswers::awaiting_save_receipt)
    }

    pub fn new(
        snapshot: &PanelSnapshot,
        session: SessionSnapshot,
        session_running: bool,
        mut preparation: Option<Preparation>,
        settings: SavedSettings,
        send: UnboundedSender<Message>,
    ) -> Self {
        let scroll = ScrollHandle::new();
        scroll.set_offset(point(px(0.0), px(snapshot.scroll.min(0.0))));
        if let Some(prep) = &mut preparation {
            prep.transcription_only = snapshot.transcription_only && !session.capture_ready;
        }
        // A new panel can arrive after the helper's last update. Only the
        // matching saved connection can inherit that terminal refusal.
        let mut cloud_speech = CloudSpeechPanel::new(settings.cloud_speech);
        if let Some(route) = session.rejected_speech_route.filter(|_| !session_running) {
            cloud_speech.reject_start(route);
        }
        Self {
            actions: None,
            selection: None,
            provider_fields: Default::default(),
            on_return: Default::default(),
            drag_header: Default::default(),
            position_locked: false,
            capture_privacy: false,
            position_saving: false,
            position_error: false,
            dragging: false,
            reload_dismissed: false,
            accessibility: None,
            settings: None,
            settings_error: false,
            settings_retry: None,
            display_share_recovery: DisplayShareRecovery::default(),
            route: if session_running && session.transcription_only {
                Route::Transcript
            } else {
                snapshot.route
            },
            trace: Trace::default(),
            trace_moved: false,
            system_audio_seen: audio::has_system_signal(&session),
            no_sound: Default::default(),
            kept_words: None,
            copied: None,
            session,
            session_running,
            compact_meeting: snapshot.compact && session_running && preparation.is_some(),
            meeting_ui: Default::default(),
            page: Default::default(),
            meeting_audio_revision: 0,
            audio_retry_revision: 0,
            probe_tick: None,
            local_answers: preparation
                .as_ref()
                .map(|_| LocalAnswers::new(settings.local_answer)),
            api_answers: preparation
                .as_ref()
                .map(|_| ApiAnswers::new(settings.api_answer)),
            custom_answers: CustomAnswers::new(settings.custom_answer),
            chatgpt_settings: ChatGptSettingsPanel::new(settings.chatgpt_answer),
            grok_build_settings: GrokBuildSettingsPanel::new(settings.grok_build_answer),
            cloud_speech,
            hint_shortcut: HintShortcutPanel::new(settings.hint_shortcut),
            panel_opacity: PanelOpacitySettings::default(),
            text_size: TextSizeSettings::default(),
            answer_language: AnswerLanguageSettings::new(settings.answer_language),
            meeting_context: MeetingContextPanel::new(settings.meeting_context),
            update_notice: None,
            screen_picker: ScreenPicker::default(),
            presentation_picker: PresentationPicker::default(),
            preparation,
            end_confirmation: None,
            ending: ending::Ending::default(),
            diagnostics: Diagnostics::default(),
            scroll,
            read_above: 0,
            send,
        }
    }

    pub(super) fn plan_settings_open(&self) -> bool {
        self.chatgpt_settings.open || self.grok_build_settings.open
    }

    pub(super) fn uses_large_text(&self) -> bool {
        self.text_size.saved > freely_storage::DEFAULT_TEXT_SIZE_PERCENT
    }

    pub(super) fn settings_language(&self) -> MeetingLanguage {
        self.preparation
            .as_ref()
            .map_or(MeetingLanguage::English, |prep| {
                prep.choices.interface_language
            })
    }

    pub fn scroll_offset(&self) -> f32 {
        self.scroll.offset().y.into()
    }

    pub fn select_route(&mut self, route: Route) {
        self.meeting_ui.line = if route == Route::Answer {
            self.meeting_ui.unseen_answer = false;
            session::StripLineOwner::Opened
        } else {
            session::StripLineOwner::Words
        };
        if self.route != route {
            self.route = route;
            self.selection = None;
            self.audio_retry_revision = self.audio_retry_revision.wrapping_add(1);
            // A queued scroll-to-bottom targets the old route's next layout.
            self.scroll = ScrollHandle::new();
            self.forget_read_lines();
            self.jump_to_latest();
        }
    }

    pub(super) fn jump_to_latest(&mut self) -> bool {
        if matches!(self.route, Route::Transcript)
            && !self.compact_meeting
            && !self.screen_picker.is_open()
            && self.end_confirmation.is_none()
        {
            self.selection = None;
            self.forget_read_lines();
            self.scroll.scroll_to_bottom();
            return true;
        }
        false
    }

    pub(super) fn reset_scroll(&self) {
        self.scroll.set_offset(point(px(0.0), px(0.0)));
    }
}

impl Render for PanelView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme();
        page::draw_with(theme);
        let settings = self
            .settings
            .as_ref()
            .filter(|settings| settings.id == window.window_handle().window_id());
        let panel = if let Some(settings) = settings {
            self.render_settings(settings, cx)
        } else if self.compact_meeting {
            self.render_compact_meeting(window.viewport_size().width, cx)
        } else {
            let size = window.viewport_size();
            self.page.window(size, window.is_window_active());
            let small_panel = size.width < px(620.0) || size.height < px(480.0);
            self.render_panel(small_panel, size.width, cx)
        };
        // Settings is an opaque page. AppKit draws the panel's glass behind
        // GPUI, so the panel itself never gets a fill (see `backdrop`).
        if settings.is_some() {
            return panel.bg(rgb(theme.palette.canvas));
        }
        // A meeting keeps the keyboard when one of its controls or pages
        // goes. The pages before a meeting and the End page do so themselves.
        let focus = self
            .preparation
            .as_ref()
            .and_then(|prep| prep.setup_focus.as_ref())
            .filter(|_| self.session_running && self.end_confirmation.is_none());
        div()
            .size_full()
            .relative()
            .when_some(focus, |root, focus| {
                root.track_focus(focus).on_key_down(navigate_tab)
            })
            .child(self.render_horizon())
            .child(panel.relative())
            .when(!self.compact_meeting, |root| {
                let edge = crate::native::RESIZE_EDGE;
                root.child(
                    self.drag_grip(PANEL_INSET - edge)
                        .absolute()
                        .top(px(edge))
                        .left(px(PANEL_INSET))
                        .right(px(PANEL_INSET)),
                )
            })
            .children(self.render_actions(window))
    }
}
