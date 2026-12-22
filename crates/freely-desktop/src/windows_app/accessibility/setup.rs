use super::{AnswerLanguageOwner, SetupWindow, Target};
use crate::windows_app::audio_choices::Action as AudioChoice;
use crate::windows_app::preparation::Part;
use crate::windows_app::settings_window::{Section, SettingsWindow};
use crate::windows_app::speech_setup;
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
        /// The failure on screen. Dismiss is bound to its words.
        failure: Option<String>,
    },
    /// The saved AI plan is checked before the meeting starts.
    Starting {
        start: PendingStart,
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
        /// The page behind a row that is open instead of the rows.
        part: Option<Part>,
        /// The receipt of the file the last meeting saved is shown.
        last_saved: bool,
        /// The failure on screen. Dismiss is bound to its words.
        failure: Option<String>,
    },
    Answers {
        editor: EntityId,
        revision: u64,
    },
    /// The ChatGPT plan or Grok Build editor in the main window. Its
    /// controls are choices bound to this page and the saved settings; the
    /// editor then checks each step against what it shows.
    PlanEditor {
        plan: Plan,
    },
    /// The cloud transcription editor in the main window, on one of its
    /// pages. The editor checks each step against what it shows.
    Speech {
        page: speech_setup::Page,
    },
    /// The instructions for the AI in the main window. The editor checks
    /// each step against the question and the text it shows.
    Instructions,
    Settings {
        window: WindowId,
        section: Section,
        source_chooser: Option<SourceChooser>,
        can_navigate: bool,
        can_save_diagnostic_report: bool,
        can_edit_answer_language: bool,
        answers_editor: Option<(EntityId, u64)>,
        speech_editor: Option<speech_setup::Page>,
        profile_revision: Option<Uuid>,
        model_action: Option<Target>,
        model_job: Option<Download>,
    },
    SavingDiagnosticReport {
        window: WindowId,
    },
    /// The primary panel while the Settings window owns input. Its one
    /// control brings that exact Settings window back to the front.
    SettingsElsewhere {
        settings: WindowId,
        can_return: bool,
    },
    /// The last meeting still closes. The page says so and takes nothing.
    Ending,
}

/// Which answer plan editor the main window shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Plan {
    ChatGpt,
    GrokBuild,
}

#[derive(Clone)]
struct Download(Arc<AtomicBool>);

impl PartialEq for Download {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// The start on screen, so that a late Cancel never stops the next one.
#[derive(Clone)]
struct PendingStart(Arc<()>);

impl PartialEq for PendingStart {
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
                speech_editor: view.speech_setup.as_ref().map(|editor| editor.page()),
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

    /// The primary panel's scope while Settings is open in its own window.
    pub(super) fn settings_elsewhere(view: &SetupWindow) -> Option<Self> {
        let settings = view.settings_window.as_ref()?;
        Some(Self {
            settings: view.desktop.as_ref()?.settings.clone(),
            page: Page::SettingsElsewhere {
                settings: settings.handle.window_id(),
                can_return: !view.native_dialog_open(),
            },
            prepare_display_privacy: false,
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
        if desktop.stopping && !view.native_dialog_open() {
            return Some(Self {
                settings: desktop.settings.clone(),
                page: Page::Ending,
                prepare_display_privacy: false,
            });
        }
        if !desktop.is_idle() || view.native_dialog_open() {
            return None;
        }
        if view.context_settings.is_some() {
            return Some(Self {
                settings: desktop.settings.clone(),
                page: Page::Instructions,
                prepare_display_privacy: view.primary_privacy_control_visible(),
            });
        }
        if let Some(start) = &view.pending_plan_start {
            return Some(Self {
                settings: desktop.settings.clone(),
                page: Page::Starting {
                    start: PendingStart(start.token().clone()),
                },
                prepare_display_privacy: view.primary_privacy_control_visible(),
            });
        }
        // The plan editors take the page before any other editor, as drawn.
        let plan = if view.chatgpt_settings.is_some() {
            Some(Plan::ChatGpt)
        } else if view.grok_build_settings.is_some() {
            Some(Plan::GrokBuild)
        } else {
            None
        };
        if let Some(plan) = plan {
            return Some(Self {
                settings: desktop.settings.clone(),
                page: Page::PlanEditor { plan },
                prepare_display_privacy: view.primary_privacy_control_visible(),
            });
        }
        let page = if let Some(start) = &view.speech_consent {
            Page::SpeechConsent {
                id: start.id,
                matching_route: start.consent.matches(&desktop.settings),
            }
        } else if let Some(editor) = &view.speech_setup {
            Page::Speech {
                page: editor.page(),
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
                failure: desktop.error.clone(),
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
                part: view.prepare_part,
                last_saved: view.prepare_part.is_none() && desktop.last_saved.is_some(),
                failure: desktop.error.clone(),
            }
        };
        Some(Self {
            settings: desktop.settings.clone(),
            page,
            prepare_display_privacy: view.primary_privacy_control_visible(),
        })
    }

    /// Prepare, the setup guide and the cloud transcription pages mix painted
    /// rows with fixed controls. UI Automation reads both in the order they
    /// are drawn: headline, header tools, each row and its fix, then the
    /// buttons of the water.
    pub(super) fn reads_in_paint_order(&self) -> bool {
        match &self.page {
            Page::Preparation { .. }
            | Page::Speech { .. }
            | Page::SpeechConsent { .. }
            | Page::Starting { .. }
            | Page::Answers { .. }
            | Page::SettingsElsewhere { .. }
            | Page::Ending
            | Page::Instructions => true,
            // What is connected and how it answers are read as they stand:
            // the rows of the first are choices, the second has fixed slots.
            Page::Settings { section, .. } => *section == Section::Answers,
            Page::Guide { guide, .. } => guide.step != Step::Welcome,
            _ => false,
        }
    }

    /// Whether the next meeting can have answers or go without them.
    pub(super) fn offers_answer_mode(&self) -> bool {
        matches!(
            self.page,
            Page::Preparation {
                transcription_only: Some(_),
                part: Some(Part::Answers),
                ..
            }
        )
    }

    /// Whether the AI answers page of Settings has this answer length.
    pub(super) fn offers_answer_length(
        &self,
        choice: freely_desktop::answer_preferences::Choice,
    ) -> bool {
        matches!(
            self.page,
            Page::Settings {
                section: Section::Answers,
                can_navigate: true,
                ..
            }
        ) && crate::windows_app::answer_options::offers(
            &freely_desktop::answer_preferences::Options::new(&self.settings),
            choice,
        )
    }

    /// Whether this page lists the ways to connect an AI.
    pub(super) fn offers_connections(&self) -> bool {
        matches!(
            self.page,
            Page::Preparation {
                part: Some(Part::Answers),
                ..
            } | Page::Settings {
                section: Section::Answers,
                answers_editor: None,
                can_navigate: true,
                ..
            }
        )
    }

    /// Whether this page shows the AI answers editor at this revision.
    pub(super) fn shows_answer_editor(&self, shown: EntityId, shown_revision: u64) -> bool {
        match self.page {
            Page::Answers {
                editor, revision, ..
            }
            | Page::Settings {
                section: Section::Answers,
                answers_editor: Some((editor, revision)),
                ..
            } => editor == shown && revision == shown_revision,
            _ => false,
        }
    }

    pub(super) fn answer_language(&self) -> Option<(AnswerLanguageOwner, &str)> {
        let owner = match self.page {
            Page::Answers {
                editor, revision, ..
            }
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

    pub(super) fn allows_audio_choice(&self, action: &AudioChoice) -> bool {
        if let AudioChoice::Cloud(step) = action {
            return match &self.page {
                Page::Speech { page }
                | Page::Settings {
                    section: Section::Audio,
                    speech_editor: Some(page),
                    ..
                } => step.belongs_to(*page),
                Page::SpeechConsent { id, .. } => step.answers_consent(*id),
                _ => false,
            };
        }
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
                Page::Preparation { last_saved, .. },
                Target::RevealLastSaved | Target::DismissLastSaved,
            ) => *last_saved,
            (Page::Preparation { failure, .. }, Target::DismissFailure) => failure.is_some(),
            (Page::Preparation { part, .. }, Target::ClosePart) => part.is_some(),
            (Page::Preparation { part, .. }, Target::GuideRefresh) => part.is_none(),
            (Page::Preparation { part, .. }, target) if target.part().is_some() => part.is_none(),
            (
                Page::Guide {
                    guide,
                    can_start,
                    model_action,
                    model_options_open,
                    failure,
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
                    (Step::Ready, Target::DismissFailure) => failure.is_some(),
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
                    // A download goes on while the rest is set up.
                    (Step::Speech | Step::Ready, target) => *model_action == Some(target),
                    _ => false,
                }
            }
            (Page::SettingsElsewhere { can_return, .. }, Target::ReturnToSettings) => *can_return,
            (Page::Speech { page }, target) if target.whisper_language().is_some() => {
                *page == speech_setup::Page::Details && can_choose_whisper_language(&self.settings)
            }
            (Page::Starting { .. }, Target::CancelStart) => true,
            (Page::SpeechConsent { .. }, Target::CancelSpeechConsent) => true,
            (Page::SpeechConsent { matching_route, .. }, Target::ConfirmSpeechConsent) => {
                *matching_route
            }
            (Page::DisplayPrivacy { can_begin, .. }, Target::BeginDisplayPrivacy) => *can_begin,
            (Page::DisplayPrivacy { .. }, Target::CancelDisplayPrivacy) => true,
            (
                Page::Preparation { .. },
                Target::ConnectAnswers
                | Target::OpenActions
                | Target::OpenSettings
                | Target::OpenMeetingContext,
            ) => true,
            (Page::Preparation { .. }, Target::GuideModelChoices) => {
                self.settings.cloud_speech.is_none()
            }
            (Page::Preparation { part, .. }, target) if target.whisper_language().is_some() => {
                *part == Some(Part::Transcription) && can_choose_whisper_language(&self.settings)
            }
            (
                Page::Preparation {
                    transcription_only, ..
                },
                Target::UseTranscriptionOnly,
            ) => *transcription_only == Some(false),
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
                        || (*section == Section::Answers
                            && target.answer_choice().is_some_and(|choice| {
                                crate::windows_app::answer_options::offers(
                                    &freely_desktop::answer_preferences::Options::new(
                                        &self.settings,
                                    ),
                                    choice,
                                )
                            }))
                        || (*section == Section::Audio
                            && (*model_action == Some(target)
                                || (target.whisper_language().is_some()
                                    && can_choose_whisper_language(&self.settings))))
                        || matches!(
                            (*section, target),
                            (
                                Section::Interface,
                                Target::Language | Target::OpenShortcuts | Target::PositionLock
                            ) | (
                                Section::Context,
                                Target::OpenMeetingContext | Target::ProfilesOpen
                            ) | (Section::Answers, Target::ConnectAnswers)
                                | (
                                    Section::About,
                                    Target::CheckUpdates | Target::OpenReleasePage
                                )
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
    if let Some(part) = target.part() {
        return view.open_part(part, cx);
    }
    match target {
        Target::ClosePart => view.close_part(cx),
        Target::DismissFailure => view.dismiss_failure(cx),
        Target::WelcomeLanguage => view.preview_language(cx),
        Target::GuideMoreOptions => view.meeting_options(cx),
        Target::GuidePrivacy => cx.open_url("ms-settings:privacy-microphone"),
        Target::GuideRefresh => view.reload_sources(cx),
        Target::GuideModelChoices => view.toggle_local_model_options(cx),
        Target::RevealLastSaved => view.reveal_last_saved(cx),
        Target::DismissLastSaved => view.dismiss_last_saved(cx),
        Target::OpenMeetingContext => view.open_context_settings(cx),
        Target::CancelStart => view.cancel_pending_plan_start(cx),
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
        Target::CloseSettings => view.request_close_settings(cx),
        Target::CheckUpdates => view.check_updates(cx),
        Target::OpenReleasePage => cx.open_url(freely_desktop::updates::RELEASES_URL),
        Target::ReturnToSettings => view.return_to_settings(cx),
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
        Target::PositionLock => {
            // The bridge checked the settings that the switch was drawn with.
            if let Some(desktop) = &view.desktop {
                let locked = desktop.settings.preferences.panel.position_locked;
                view.set_position_lock(!locked, cx);
            }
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
        Target::UseTranscriptionOnly if !view.transcription_only => {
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
            } else if let Some(action) = target.answer_option() {
                if let Some(desktop) = &view.desktop {
                    // The accessibility bridge already checked the full settings snapshot.
                    let expected =
                        freely_desktop::answer_preferences::Options::new(&desktop.settings);
                    view.edit_answer_option(&expected, action, window, cx);
                }
            } else if let Some(choice) = target.answer_choice() {
                view.choose_saved_answer_option(choice, window, cx);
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

    /// Prepare with the receipt of the last saved file, or without it.
    pub(super) fn with_last_saved(mut self, shown: bool) -> Self {
        if let Page::Preparation { last_saved, .. } = &mut self.page {
            *last_saved = shown;
        }
        self
    }

    /// Prepare or the guide with a failure on screen.
    pub(super) fn with_failure(mut self, error: &str) -> Self {
        if let Page::Preparation { failure, .. } | Page::Guide { failure, .. } = &mut self.page {
            *failure = Some(error.to_owned());
        }
        self
    }

    /// The page behind a row of Prepare.
    pub(super) fn with_part(mut self, open: Part) -> Self {
        if let Page::Preparation { part, .. } = &mut self.page {
            *part = Some(open);
        }
        self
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
                speech_editor: None,
                profile_revision: None,
                model_action: download.as_ref().map(|_| Target::CancelModel),
                model_job: download.map(Download),
            },
        }
    }

    pub(super) fn settings_elsewhere_fixture(settings: WindowId, can_return: bool) -> Self {
        Self {
            settings: DesktopSettings::default(),
            page: Page::SettingsElsewhere {
                settings,
                can_return,
            },
            prepare_display_privacy: false,
        }
    }

    pub(super) fn plan_editor_fixture(plan: Plan) -> Self {
        Self {
            settings: DesktopSettings::default(),
            page: Page::PlanEditor { plan },
            prepare_display_privacy: false,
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
                failure: None,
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

    /// The preparation page with its model list or a source list open.
    pub(super) fn with_open_lists(mut self, models: bool, chooser: Option<SourceChooser>) -> Self {
        if let Page::Preparation {
            model_options_open,
            source_chooser,
            ..
        } = &mut self.page
        {
            *model_options_open = models;
            *source_chooser = chooser;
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
                part: None,
                last_saved: false,
                failure: None,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Invocation, Scope as WindowScope};
    use super::*;

    fn window(id: u64) -> WindowId {
        WindowId::from(id)
    }

    #[test]
    fn the_panel_behind_settings_offers_only_return_to_settings() {
        let scope =
            WindowScope::Setup(Box::new(Scope::settings_elsewhere_fixture(window(7), true)));
        for target in Target::ALL.iter().copied() {
            let expected =
                (target == Target::ReturnToSettings).then_some(Invocation::Setup(target));
            assert_eq!(scope.invocation(target), expected, "{target:?}");
        }
        assert_eq!(
            WindowScope::Setup(Box::new(Scope::settings_elsewhere_fixture(
                window(7),
                false
            )))
            .invocation(Target::ReturnToSettings),
            None,
            "A native dialog keeps Settings where it is"
        );
    }

    #[test]
    fn nothing_can_be_pressed_while_the_last_meeting_ends() {
        let scope = Scope {
            page: Page::Ending,
            ..Scope::settings_elsewhere_fixture(window(7), true)
        };
        assert!(scope.reads_in_paint_order());
        let scope = WindowScope::Setup(Box::new(scope));
        for target in Target::ALL.iter().copied() {
            assert_eq!(scope.invocation(target), None, "{target:?}");
        }
    }

    #[test]
    fn the_saved_file_receipt_acts_only_while_prepare_shows_it() {
        let receipt = [Target::RevealLastSaved, Target::DismissLastSaved];
        let prepare =
            |shown| WindowScope::Setup(Box::new(Scope::fixture(None, true).with_last_saved(shown)));
        for shown in [false, true] {
            for target in receipt {
                let expected = shown.then_some(Invocation::Setup(target));
                assert_eq!(prepare(shown).invocation(target), expected, "{target:?}");
            }
        }
        // The flag binds the receipt: a press painted while it showed never
        // reaches a page where it was dismissed, and the reverse.
        for target in receipt {
            assert!(!prepare(true).same_owner(&prepare(false), target));
            assert!(prepare(true).same_owner(&prepare(true), target));
        }
        // No other page draws the receipt.
        for page in [
            Scope::plan_editor_fixture(Plan::ChatGpt),
            Scope::speech_consent_fixture(Uuid::new_v4(), true),
            Scope::guide_fixture(Guide::new(Step::Answers, Audio::Checking, true, false)),
            Scope::settings_elsewhere_fixture(window(7), true),
            Scope::display_privacy_fixture(window(7), 1),
            Scope::settings_fixture(window(7), Section::Interface, true, None),
        ] {
            let scope = WindowScope::Setup(Box::new(page.with_last_saved(true)));
            for target in receipt {
                assert_eq!(scope.invocation(target), None, "{target:?}");
            }
        }
    }

    #[test]
    fn a_row_opens_from_the_rows_and_done_closes_only_an_open_page() {
        let rows = [
            Target::ChangeAudio,
            Target::ChangeTranscription,
            Target::ChangeAnswers,
            Target::ChangeNotes,
        ];
        let overview = WindowScope::Setup(Box::new(Scope::fixture(None, true)));
        let audio = WindowScope::Setup(Box::new(Scope::fixture(None, true).with_part(Part::Audio)));
        for row in rows {
            assert_eq!(overview.invocation(row), Some(Invocation::Setup(row)));
            assert_eq!(audio.invocation(row), None);
            // A press painted on the rows never reaches an open page.
            assert!(!overview.same_owner(&audio, row));
        }
        assert_eq!(overview.invocation(Target::ClosePart), None);
        for scope in [&overview, &audio] {
            assert_eq!(
                scope.invocation(Target::StartMeeting),
                Some(Invocation::Setup(Target::StartMeeting))
            );
        }
        assert_eq!(
            audio.invocation(Target::ClosePart),
            Some(Invocation::Setup(Target::ClosePart))
        );
    }

    #[test]
    fn a_download_can_be_cancelled_from_the_review_too() {
        let cancel = Target::CancelModel;
        let page = |step, downloading: bool| {
            let mut scope = Scope::guide_fixture(Guide::new(step, Audio::Selected, true, false));
            if let Page::Guide { model_action, .. } = &mut scope.page {
                *model_action = downloading.then_some(cancel);
            }
            scope
        };
        for step in [Step::Speech, Step::Ready] {
            assert!(page(step, true).allows(cancel));
            assert!(!page(step, false).allows(cancel));
        }
        assert!(!page(Step::Answers, true).allows(cancel));
    }

    #[test]
    fn the_editor_offers_the_speech_language_only_beside_a_service_that_takes_it() {
        let russian = Target::ALL
            .iter()
            .copied()
            .find(|target| target.whisper_language() == Some("ru"))
            .unwrap();
        let editor = |page, saved: bool| {
            let provider = freely_storage::CloudSpeechProvider::Deepgram;
            let mut settings = DesktopSettings::default();
            settings.cloud_speech = saved.then(|| {
                freely_storage::CloudSpeechSettings::new(
                    provider,
                    freely_storage::CloudSpeechRegion::Global,
                    freely_desktop::cloud_speech::suggested_model(provider).into(),
                )
            });
            Scope {
                settings,
                prepare_display_privacy: false,
                page: Page::Speech { page },
            }
        };
        assert!(editor(speech_setup::Page::Details, true).allows(russian));
        assert!(!editor(speech_setup::Page::Services, true).allows(russian));
        assert!(!editor(speech_setup::Page::Details, false).allows(russian));
    }

    #[test]
    fn dismiss_puts_away_only_the_failure_it_was_painted_for() {
        let prepare = |error: Option<&str>| {
            let page = Scope::fixture(None, true);
            WindowScope::Setup(Box::new(match error {
                Some(error) => page.with_failure(error),
                None => page,
            }))
        };
        let dismiss = Target::DismissFailure;
        assert_eq!(prepare(None).invocation(dismiss), None);
        let first = prepare(Some("No microphone"));
        assert_eq!(first.invocation(dismiss), Some(Invocation::Setup(dismiss)));
        assert!(!first.same_owner(&prepare(Some("No network")), dismiss));
        // In the guide only Review says that a start failed.
        let guide = |step| Scope::guide_fixture(Guide::new(step, Audio::Selected, true, false));
        assert!(guide(Step::Ready)
            .with_failure("No network")
            .allows(dismiss));
        assert!(!guide(Step::Ready).allows(dismiss));
        assert!(!guide(Step::Speech)
            .with_failure("No network")
            .allows(dismiss));
    }

    #[test]
    fn cancel_stops_only_the_start_it_was_painted_for() {
        let starting = || {
            WindowScope::Setup(Box::new(Scope {
                settings: DesktopSettings::default(),
                page: Page::Starting {
                    start: PendingStart(Arc::new(())),
                },
                prepare_display_privacy: false,
            }))
        };
        let (first, next) = (starting(), starting());
        for target in Target::ALL.iter().copied() {
            let expected = (target == Target::CancelStart).then_some(Invocation::Setup(target));
            assert_eq!(first.invocation(target), expected, "{target:?}");
        }
        assert!(first.same_owner(&first.clone(), Target::CancelStart));
        assert!(!first.same_owner(&next, Target::CancelStart));
        assert!(!Scope::fixture(None, true).allows(Target::CancelStart));
    }

    #[test]
    fn return_to_settings_is_bound_to_the_settings_window_it_was_painted_for() {
        let painted =
            WindowScope::Setup(Box::new(Scope::settings_elsewhere_fixture(window(7), true)));
        let reopened =
            WindowScope::Setup(Box::new(Scope::settings_elsewhere_fixture(window(8), true)));
        assert!(painted.same_owner(&painted, Target::ReturnToSettings));
        assert!(!painted.same_owner(&reopened, Target::ReturnToSettings));
    }
}
