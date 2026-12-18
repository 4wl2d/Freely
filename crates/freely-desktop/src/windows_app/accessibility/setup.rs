use super::{AnswerLanguageOwner, SetupWindow, Target};
use crate::windows_app::settings_window::{Section, SettingsWindow};
use crate::windows_app::{can_choose_whisper_language, Desktop, ModelState, SourceChooser};
use freely_desktop::local_speech::{whisper_models, WHISPER_ENGINE_LINKED};
use freely_desktop::onboarding::Step;
use freely_desktop::windows_onboarding::{Audio, Guide};
use freely_storage::{DesktopLocalSpeechModel, DesktopSettings, InterfaceLanguage};
use gpui::{Context, EntityId, Window, WindowId};
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use uuid::Uuid;

#[derive(Clone, PartialEq)]
pub(super) struct Scope {
    settings: DesktopSettings,
    page: Page,
    prepare_display_privacy: bool,
}

#[derive(Clone, PartialEq)]
enum Page {
    Shortcuts {
        window: WindowId,
        editor: Uuid,
        choice: Option<freely_storage::ShortcutChord>,
        in_settings: bool,
    },
    Guide {
        guide: Guide,
        can_start: bool,
        transcription_only: bool,
        model_action: Option<Target>,
        job: Option<Download>,
        model_options_open: bool,
        source_chooser: Option<SourceChooser>,
    },
    SpeechConsent {
        id: Uuid,
        matching_route: bool,
    },
    DisplayPrivacy {
        window: WindowId,
        generation: u64,
        can_begin: bool,
        in_settings: bool,
    },
    Preparation {
        transcription_only: Option<bool>,
        model_action: Option<Target>,
        job: Option<Download>,
        can_start: bool,
        context: Option<[u8; 32]>,
        context_committed: bool,
        model_options_open: bool,
        source_chooser: Option<SourceChooser>,
    },
    Answers {
        editor: EntityId,
        revision: u64,
    },
    Settings {
        window: WindowId,
        section: Section,
        source_chooser: Option<SourceChooser>,
        can_navigate: bool,
        can_save_diagnostic_report: bool,
        can_edit_answer_language: bool,
        answers_editor: Option<(EntityId, u64)>,
        profile_revision: Option<Uuid>,
        model_action: Option<Target>,
        model_job: Option<Download>,
    },
    SavingDiagnosticReport {
        window: WindowId,
    },
}

#[derive(Clone)]
struct Download(Arc<AtomicBool>);

impl PartialEq for Download {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

fn model_action(desktop: &Desktop) -> Option<Target> {
    let model = &desktop.local_model;
    let cloud_speech = desktop.settings.cloud_speech.is_some();
    let selection_matches = model.selection == desktop.settings.local_speech;
    if selection_matches
        && matches!(model.state, ModelState::Downloading)
        && model
            .cancel
            .as_ref()
            .is_some_and(|cancel| !cancel.load(Ordering::Acquire))
    {
        Some(Target::CancelModel)
    } else if !cloud_speech && model.cancel.is_none() {
        if !selection_matches {
            Some(Target::VerifyModel)
        } else {
            match model.state {
                ModelState::DownloadNeeded if model.installation.is_some() => {
                    Some(Target::DownloadModel)
                }
                ModelState::Failed(_) if model.installation.is_some() => Some(Target::RetryModel),
                _ => None,
            }
        }
    } else {
        None
    }
}

impl Scope {
    pub(super) fn settings_title(&self) -> Option<&'static str> {
        matches!(
            self.page,
            Page::Settings { .. }
                | Page::Shortcuts {
                    in_settings: true,
                    ..
                }
                | Page::SavingDiagnosticReport { .. }
                | Page::DisplayPrivacy {
                    in_settings: true,
                    ..
                }
        )
        .then_some(match self.settings.interface_language {
            InterfaceLanguage::English => "Freely Settings",
            InterfaceLanguage::Russian => "Настройки Freely",
        })
    }

    pub(super) fn shortcuts(
        view: &SetupWindow,
        window: &Window,
        editor: &crate::windows_app::hotkey::HintShortcutEditor,
    ) -> Option<Self> {
        if view.native_dialog_open() || view.actions.is_some() {
            return None;
        }
        let desktop = view.desktop.as_ref()?;
        if desktop.stopping
            || desktop
                .meeting
                .as_ref()
                .is_some_and(|meeting| meeting.confirm_end)
        {
            return None;
        }
        Some(Self {
            settings: desktop.settings.clone(),
            page: Page::Shortcuts {
                window: Window::window_handle(window).window_id(),
                editor: editor.id,
                choice: editor.choice,
                in_settings: !view.primary_window(window),
            },
            prepare_display_privacy: false,
        })
    }

    pub(super) fn display_privacy(
        view: &SetupWindow,
        window: &Window,
        generation: u64,
    ) -> Option<Self> {
        Some(Self {
            settings: view.desktop.as_ref()?.settings.clone(),
            page: Page::DisplayPrivacy {
                window: Window::window_handle(window).window_id(),
                generation,
                can_begin: !view.native_dialog_open(),
                in_settings: !view.primary_window(window),
            },
            prepare_display_privacy: false,
        })
    }

    pub(super) fn settings(view: &SetupWindow, settings: &SettingsWindow) -> Option<Self> {
        let desktop = view.desktop.as_ref()?;
        if !desktop.is_idle() {
            return None;
        }
        let window = settings.handle.window_id();
        let diagnostics = settings.section == Section::Diagnostics;
        if view.native_dialog_open() {
            // Keep the report status readable while all Settings actions are retired.
            return (diagnostics && view.diagnostic_export.busy() && view.diagnostics_visible())
                .then(|| Self::saving_diagnostic_report(desktop.settings.clone(), window));
        }
        let audio = settings.section == Section::Audio;
        Some(Self {
            settings: desktop.settings.clone(),
            prepare_display_privacy: settings.section == Section::Privacy
                && view.settings_chrome_visible(),
            page: Page::Settings {
                window,
                section: settings.section,
                source_chooser: desktop.chooser.filter(|_| audio),
                can_navigate: view.settings_chrome_visible(),
                can_save_diagnostic_report: diagnostics && view.can_save_diagnostic_report(),
                can_edit_answer_language: view.settings_answer_language(settings).is_some(),
                profile_revision: view
                    .context_settings
                    .as_ref()
                    .and_then(|settings| settings.profile_revision()),
                answers_editor: view
                    .answer_setup
                    .as_ref()
                    .map(|editor| (editor.address.entity_id(), editor.accessibility_revision())),
                model_action: audio.then(|| model_action(desktop)).flatten(),
                model_job: desktop
                    .local_model
                    .cancel
                    .as_ref()
                    .filter(|_| audio)
                    .cloned()
                    .map(Download),
            },
        })
    }

    pub(super) fn saving_diagnostic_report(settings: DesktopSettings, window: WindowId) -> Self {
        Self {
            settings,
            page: Page::SavingDiagnosticReport { window },
            prepare_display_privacy: false,
        }
    }

    pub(super) fn current(view: &SetupWindow, cx: &Context<SetupWindow>) -> Option<Self> {
        let desktop = view.desktop.as_ref()?;
        if !desktop.is_idle()
            || view.pending_plan_start.is_some()
            || view.context_settings.is_some()
            || view.chatgpt_settings.is_some()
            || view.grok_build_settings.is_some()
            || view.speech_setup.is_some()
            || view.native_dialog_open()
        {
            return None;
        }

        let page = if let Some(start) = &view.speech_consent {
            Page::SpeechConsent {
                id: start.id,
                matching_route: start.consent.matches(&desktop.settings),
            }
        } else if let Some(editor) = &view.answer_setup {
            Page::Answers {
                editor: editor.address.entity_id(),
                revision: editor.accessibility_revision(),
            }
        } else if let Some(guide) = desktop.guide() {
            Page::Guide {
                guide,
                can_start: desktop.can_start(view.transcription_only),
                transcription_only: view.transcription_only,
                model_action: model_action(desktop),
                job: desktop.local_model.cancel.as_ref().cloned().map(Download),
                source_chooser: desktop.chooser,
                model_options_open: view.local_model_options_open,
            }
        } else {
            let context = view
                .meeting_context_draft
                .as_ref()
                .and_then(|draft| draft.snapshot(cx));
            let context_committed = view.meeting_context_draft.is_none() || context.is_some();
            // Bind an old Start invocation to the same committed draft without publishing it.
            let context = context.map(|draft| {
                let mut hash = Sha256::new();
                hash.update(draft.notes.len().to_le_bytes());
                hash.update(draft.notes.as_bytes());
                hash.update(draft.pinned_facts.as_bytes());
                hash.finalize().into()
            });
            Page::Preparation {
                transcription_only: desktop
                    .can_change_answer_mode(view.transcription_only)
                    .then_some(view.transcription_only),
                model_action: model_action(desktop),
                job: desktop.local_model.cancel.as_ref().cloned().map(Download),
                can_start: desktop.can_start(view.transcription_only),
                context,
                context_committed,
                model_options_open: view.local_model_options_open,
                source_chooser: desktop.chooser,
            }
        };
        Some(Self {
            settings: desktop.settings.clone(),
            page,
            prepare_display_privacy: view.primary_privacy_control_visible(),
        })
    }

    pub(super) fn answer_language(&self) -> Option<(AnswerLanguageOwner, &str)> {
        let owner = match self.page {
            Page::Answers { editor, revision }
            | Page::Settings {
                section: Section::Answers,
                answers_editor: Some((editor, revision)),
                ..
            } => AnswerLanguageOwner::Editor { editor, revision },
            Page::Settings {
                window,
                can_edit_answer_language: true,
                ..
            } => AnswerLanguageOwner::Settings(window),
            _ => return None,
        };
        Some((owner, &self.settings.preferences.ai.answer_language))
    }

    pub(super) fn allows_audio_choice(
        &self,
        action: &crate::windows_app::audio_choices::Action,
    ) -> bool {
        if let Page::Guide { guide, .. } = &self.page {
            return action.available_on(guide.step);
        }
        matches!(
            self.page,
            Page::Preparation { .. }
                | Page::Settings {
                    section: Section::Audio,
                    can_navigate: true,
                    ..
                }
        )
    }

    pub(super) fn allows(&self, target: Target) -> bool {
        if target == Target::PrepareDisplayPrivacy {
            return self.prepare_display_privacy;
        }
        if target.next_answer_language().is_some() {
            return self.answer_language().is_some();
        }
        match (&self.page, target) {
            (Page::Shortcuts { in_settings, .. }, target) => {
                target.shortcut_index().is_some()
                    || target.opacity().is_some()
                    || matches!(
                        target,
                        Target::SaveShortcut | Target::CloseShortcuts | Target::DisableShortcut
                    )
                    || (*in_settings && target == Target::CloseSettings)
            }
            (
                Page::Guide {
                    guide,
                    can_start,
                    model_action,
                    model_options_open,
                    ..
                },
                target,
            ) => {
                if let Some(action) = target.guide_action() {
                    return guide.next(action).is_some();
                }
                let local = self.settings.cloud_speech.is_none();
                match (guide.step, target) {
                    (Step::Welcome, Target::WelcomeLanguage)
                    | (Step::Answers, Target::ConnectAnswers)
                    | (Step::Ready, Target::GuideMoreOptions) => true,
                    (Step::Ready, Target::StartMeeting) => *can_start,
                    (Step::Audio, Target::GuidePrivacy) => {
                        self.settings.preferences.audio.microphone_enabled
                    }
                    (Step::Audio, Target::GuideRefresh) => guide.audio != Audio::Checking,
                    (Step::Speech, Target::GuideModelChoices) => local,
                    (Step::Speech, target) if target.whisper_language().is_some() => {
                        can_choose_whisper_language(&self.settings)
                    }
                    (Step::Speech, Target::ChooseLocalParakeet) => local && *model_options_open,
                    (
                        Step::Speech,
                        Target::ChooseLocalWhisperFast | Target::ChooseLocalWhisperQuality,
                    ) => local && *model_options_open && WHISPER_ENGINE_LINKED,
                    (Step::Speech, target) => *model_action == Some(target),
                    _ => false,
                }
            }
            (Page::SpeechConsent { .. }, Target::CancelSpeechConsent) => true,
            (Page::SpeechConsent { matching_route, .. }, Target::ConfirmSpeechConsent) => {
                *matching_route
            }
            (Page::DisplayPrivacy { can_begin, .. }, Target::BeginDisplayPrivacy) => *can_begin,
            (Page::DisplayPrivacy { .. }, Target::CancelDisplayPrivacy) => true,
            (
                Page::Preparation { .. },
                Target::Language
                | Target::ConnectAnswers
                | Target::OpenActions
                | Target::OpenSettings
                | Target::OpenShortcuts,
            ) => true,
            (
                Page::Preparation {
                    transcription_only, ..
                },
                Target::UseTranscriptionOnly,
            ) => *transcription_only == Some(false),
            (
                Page::Preparation {
                    transcription_only, ..
                },
                Target::UseSavedAnswerModel,
            ) => *transcription_only == Some(true),
            (Page::Preparation { .. }, Target::ChooseLocalParakeet) => {
                self.settings.cloud_speech.is_none()
            }
            (
                Page::Preparation { .. },
                Target::ChooseLocalWhisperFast | Target::ChooseLocalWhisperQuality,
            ) => self.settings.cloud_speech.is_none() && WHISPER_ENGINE_LINKED,
            (
                Page::Preparation {
                    can_start,
                    context_committed,
                    ..
                },
                Target::StartMeeting,
            ) => *can_start && *context_committed,
            (Page::Preparation { model_action, .. }, target) => *model_action == Some(target),
            (Page::Answers { .. }, Target::BackFromAnswers) => true,
            (
                Page::Answers { .. }
                | Page::Settings {
                    section: Section::Answers,
                    answers_editor: Some(_),
                    ..
                },
                Target::TestImage,
            ) => self.settings.api_answer.as_ref().is_some_and(|saved| {
                saved.provider.supports_image_probe() && !saved.image_input_verified()
            }),
            (Page::Settings { .. }, Target::CloseSettings) => true,
            (
                Page::Settings {
                    section: Section::Context,
                    profile_revision: Some(_),
                    ..
                },
                target,
            ) if target.profile_action().is_some() => true,
            (Page::Settings { answers_editor, .. }, Target::BackFromAnswers) => {
                answers_editor.is_some()
            }
            (
                Page::Settings {
                    section,
                    can_navigate,
                    can_save_diagnostic_report,
                    model_action,
                    ..
                },
                target,
            ) => {
                *can_navigate
                    && (target.settings_section().is_some()
                        || (target == Target::SaveDiagnosticReport && *can_save_diagnostic_report)
                        || (*section == Section::Interface && target.opacity().is_some())
                        || (*section == Section::Answers
                            && target.answer_option().is_some_and(|action| {
                                freely_desktop::answer_preferences::Options::new(&self.settings)
                                    .allows(action)
                            }))
                        || (*section == Section::Audio
                            && (*model_action == Some(target)
                                || (target.whisper_language().is_some()
                                    && can_choose_whisper_language(&self.settings))))
                        || matches!(
                            (*section, target),
                            (Section::Interface, Target::Language | Target::OpenShortcuts)
                                | (Section::Context, Target::ProfilesOpen)
                                | (Section::Answers, Target::ConnectAnswers)
                        ))
            }
            _ => false,
        }
    }
}

pub(in crate::windows_app) fn invoke(
    target: Target,
    view: &mut SetupWindow,
    window: &mut Window,
    cx: &mut Context<SetupWindow>,
) {
    if let Some(action) = target.guide_action() {
        return view.guide_action(action, cx);
    }
    match target {
        Target::WelcomeLanguage => view.preview_language(cx),
        Target::GuideMoreOptions => view.meeting_options(cx),
        Target::GuidePrivacy => cx.open_url("ms-settings:privacy-microphone"),
        Target::GuideRefresh => view.reload_sources(cx),
        Target::GuideModelChoices => view.toggle_local_model_options(cx),
        Target::CancelSpeechConsent => view.cancel_speech_consent(cx),
        Target::ConfirmSpeechConsent => view.confirm_speech_start(window, cx),
        Target::PrepareDisplayPrivacy => view.confirm_display_privacy(cx),
        Target::BeginDisplayPrivacy => view.begin_display_privacy(cx),
        Target::CancelDisplayPrivacy => view.cancel_display_privacy(cx),
        Target::OpenActions => view.toggle_actions(window, cx),
        Target::OpenSettings => view.open_settings(cx),
        Target::OpenShortcuts => view.open_hint_shortcuts(window, cx),
        Target::DisableShortcut => view.choose_hint_shortcut(None, cx),
        Target::SaveShortcut => view.save_hint_shortcut(cx),
        Target::CloseShortcuts => view.close_hint_shortcuts(cx),
        Target::ProfilesOpen => view.open_profiles(window, cx),
        Target::CloseSettings => view.close_settings(cx),
        Target::SaveDiagnosticReport => view.save_diagnostic_report(window, cx),
        Target::Language => {
            let Some(desktop) = &view.desktop else {
                return;
            };
            let language = match desktop.settings.interface_language {
                InterfaceLanguage::English => InterfaceLanguage::Russian,
                InterfaceLanguage::Russian => InterfaceLanguage::English,
            };
            view.edit_settings(cx, |settings| settings.interface_language = language);
        }
        Target::VerifyModel => view.prepare_model(false, cx),
        Target::DownloadModel | Target::RetryModel => view.prepare_model(true, cx),
        Target::CancelModel => view.cancel_model(cx),
        Target::ChooseLocalParakeet => {
            view.choose_local_model(DesktopLocalSpeechModel::Parakeet, cx)
        }
        Target::ChooseLocalWhisperFast | Target::ChooseLocalWhisperQuality
            if WHISPER_ENGINE_LINKED =>
        {
            let model = whisper_models().ok().and_then(|models| {
                models.iter().find(|model| {
                    if target == Target::ChooseLocalWhisperFast {
                        model.is_fast_recommendation()
                    } else {
                        model.is_quality_recommendation()
                    }
                })
            });
            if let Some(model) = model {
                view.choose_local_model(
                    DesktopLocalSpeechModel::Whisper {
                        model_id: model.manifest().id.clone(),
                    },
                    cx,
                );
            }
        }
        Target::ConnectAnswers => view.open_answers(cx),
        Target::TestImage => {
            // The bridge verified the editor revision and the exact settings snapshot.
            if let Some(shown) = view
                .desktop
                .as_ref()
                .and_then(|desktop| desktop.settings.api_answer.clone())
            {
                view.verify_saved_answer_image(&shown, cx);
            }
        }
        Target::BackFromAnswers => view.close_answers(cx),
        Target::UseTranscriptionOnly | Target::UseSavedAnswerModel
            if view.transcription_only == (target == Target::UseSavedAnswerModel) =>
        {
            view.toggle_transcription_only(window, cx);
        }
        Target::StartMeeting => view.start_meeting(window, cx),
        _ => {
            if let Some(percent) = target.opacity() {
                view.set_backdrop_opacity(percent, window, cx);
            } else if let Some(index) = target.shortcut_index() {
                if let Some(chord) = crate::windows_app::hotkey::choices().nth(index) {
                    view.choose_hint_shortcut(Some(chord), cx);
                }
            } else if let Some(action) = target.profile_action() {
                view.profile_action(action, window, cx);
            } else if let Some(action) = target.answer_option() {
                if let Some(desktop) = &view.desktop {
                    // The accessibility bridge already checked the full settings snapshot.
                    let expected =
                        freely_desktop::answer_preferences::Options::new(&desktop.settings);
                    view.edit_answer_option(&expected, action, window, cx);
                }
            } else if let Some(section) = target.settings_section() {
                view.choose_settings_section(section, cx);
            } else if let Some(language) = target.whisper_language() {
                view.choose_whisper_language(language, window, cx);
            }
        }
    }
}

#[cfg(test)]
impl Scope {
    pub(super) fn answers_fixture(saved: freely_storage::ApiAnswerSettings, revision: u64) -> Self {
        let mut settings = DesktopSettings::default();
        settings.api_answer = Some(saved);
        Self {
            settings,
            page: Page::Answers {
                editor: EntityId::from(0x100000001u64),
                revision,
            },
            prepare_display_privacy: false,
        }
    }

    pub(super) fn with_saved_settings(mut self, settings: DesktopSettings) -> Self {
        self.settings = settings;
        self
    }

    pub(super) fn with_profile_revision(mut self, revision: Uuid) -> Self {
        if let Page::Settings {
            profile_revision, ..
        } = &mut self.page
        {
            *profile_revision = Some(revision);
        }
        self
    }

    pub(super) fn display_privacy_fixture(window: WindowId, generation: u64) -> Self {
        Self {
            settings: DesktopSettings::default(),
            page: Page::DisplayPrivacy {
                window,
                generation,
                can_begin: true,
                in_settings: true,
            },
            prepare_display_privacy: false,
        }
    }

    pub(super) fn settings_fixture(
        window: WindowId,
        section: Section,
        can_navigate: bool,
        download: Option<Arc<AtomicBool>>,
    ) -> Self {
        Self {
            settings: DesktopSettings::default(),
            prepare_display_privacy: section == Section::Privacy && can_navigate,
            page: Page::Settings {
                window,
                section,
                source_chooser: None,
                can_navigate,
                can_save_diagnostic_report: section == Section::Diagnostics && can_navigate,
                can_edit_answer_language: section == Section::Answers && can_navigate,
                answers_editor: None,
                profile_revision: None,
                model_action: download.as_ref().map(|_| Target::CancelModel),
                model_job: download.map(Download),
            },
        }
    }

    pub(super) fn speech_consent_fixture(id: Uuid, matching_route: bool) -> Self {
        Self {
            settings: DesktopSettings::default(),
            page: Page::SpeechConsent { id, matching_route },
            prepare_display_privacy: false,
        }
    }

    pub(super) fn welcome_fixture(language: InterfaceLanguage) -> Self {
        let mut fixture =
            Self::guide_fixture(Guide::new(Step::Welcome, Audio::Checking, false, false));
        fixture.settings.interface_language = language;
        fixture
    }

    pub(super) fn guide_fixture(guide: Guide) -> Self {
        Self {
            settings: DesktopSettings::default(),
            page: Page::Guide {
                guide,
                can_start: guide.step == Step::Ready,
                transcription_only: false,
                model_action: None,
                job: None,
                source_chooser: None,
                model_options_open: false,
            },
            prepare_display_privacy: false,
        }
    }

    pub(super) fn with_answer_mode(mut self, enabled: bool) -> Self {
        if let Page::Preparation {
            transcription_only, ..
        } = &mut self.page
        {
            *transcription_only = Some(enabled);
        }
        self
    }

    pub(super) fn fixture(download: Option<Arc<AtomicBool>>, can_start: bool) -> Self {
        Self {
            settings: DesktopSettings::default(),
            prepare_display_privacy: false,
            page: Page::Preparation {
                transcription_only: None,
                model_action: download.as_ref().map(|_| Target::CancelModel),
                job: download.map(Download),
                can_start,
                context: None,
                context_committed: true,
                model_options_open: false,
                source_chooser: None,
            },
        }
    }
}
