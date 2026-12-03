use super::settings_window::Section;
use super::{AnswerLanguageOwner, Meeting, MeetingFile, SetupWindow, WhisperLanguageSelection};
use accesskit::{
    Action, ActionHandler, ActionRequest, ActivationHandler, Live, Node, NodeId, Rect, Role,
    TreeId, TreeInfo, TreeUpdate,
};
use accesskit_windows::SubclassingAdapter;
use freely_app::QuickAction;
use freely_core::{AnswerState, AudioSource, SessionPhase};
use gpui::{canvas, px, Context, IntoElement, Styled, Window};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use tokio::sync::mpsc;
use uuid::Uuid;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindowVisible};

mod setup;

pub(super) use setup::invoke as invoke_setup;

pub(super) fn readable_answer_text(answer: &AnswerState) -> Option<&str> {
    (!answer.text.trim().is_empty()).then_some(answer.text.as_str())
}

const ROOT: NodeId = NodeId(0);
const NODE_COUNT: usize = Target::ChooseLocalWhisperQuality as usize + 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Target {
    Status,
    CompactElapsedTime,
    CompactMicrophone,
    CompactComputerAudio,
    Hint,
    Say,
    Clarify,
    Summary,
    Answer,
    NextAnswerLanguageStatus,
    NextAnswerLanguageEnglish,
    NextAnswerLanguageRussian,
    ModelStatus,
    Language,
    VerifyModel,
    DownloadModel,
    RetryModel,
    CancelModel,
    ConnectAnswers,
    BackFromAnswers,
    StartMeeting,
    WelcomeIntro,
    WelcomeLanguage,
    WelcomeLocal,
    WelcomeConnectAnswers,
    SpeechConsentDisclosure,
    CancelSpeechConsent,
    ConfirmSpeechConsent,
    OpenSettings,
    CloseSettings,
    SettingsAudio,
    WhisperLanguageStatus,
    WhisperLanguageAuto,
    WhisperLanguageEnglish,
    WhisperLanguageRussian,
    SettingsAnswers,
    SettingsContext,
    SettingsInterface,
    SettingsPrivacy,
    SettingsDiagnostics,
    DiagnosticReportDisclosure,
    SaveDiagnosticReport,
    DiagnosticReportStatus,
    PrepareDisplayPrivacy,
    BeginDisplayPrivacy,
    CancelDisplayPrivacy,
    DisplayPrivacyDisclosure,
    EndWithoutSaving,
    ContinueMeeting,
    EndSaveTranscriptText,
    EndSaveTranscriptMarkdown,
    EndSaveSummaryText,
    EndSaveSummaryMarkdown,
    WindowFeedback,
    ResumeMicrophone,
    ResumeSystemAudio,
    ExpandMeeting,
    CollapseMeeting,
    OfferEndMeeting,
    PauseMeeting,
    ResumeMeeting,
    RevokeCloudSpeech,
    CloudSpeechStatus,
    ChooseLocalParakeet,
    ChooseLocalWhisperFast,
    ChooseLocalWhisperQuality,
}

impl Target {
    const ALL: [Self; NODE_COUNT] = [
        Self::Status,
        Self::CompactElapsedTime,
        Self::CompactMicrophone,
        Self::CompactComputerAudio,
        Self::Hint,
        Self::Say,
        Self::Clarify,
        Self::Summary,
        Self::Answer,
        Self::NextAnswerLanguageStatus,
        Self::NextAnswerLanguageEnglish,
        Self::NextAnswerLanguageRussian,
        Self::ModelStatus,
        Self::Language,
        Self::VerifyModel,
        Self::DownloadModel,
        Self::RetryModel,
        Self::CancelModel,
        Self::ConnectAnswers,
        Self::BackFromAnswers,
        Self::StartMeeting,
        Self::WelcomeIntro,
        Self::WelcomeLanguage,
        Self::WelcomeLocal,
        Self::WelcomeConnectAnswers,
        Self::SpeechConsentDisclosure,
        Self::CancelSpeechConsent,
        Self::ConfirmSpeechConsent,
        Self::OpenSettings,
        Self::CloseSettings,
        Self::SettingsAudio,
        Self::WhisperLanguageStatus,
        Self::WhisperLanguageAuto,
        Self::WhisperLanguageEnglish,
        Self::WhisperLanguageRussian,
        Self::SettingsAnswers,
        Self::SettingsContext,
        Self::SettingsInterface,
        Self::SettingsPrivacy,
        Self::SettingsDiagnostics,
        Self::DiagnosticReportDisclosure,
        Self::SaveDiagnosticReport,
        Self::DiagnosticReportStatus,
        Self::PrepareDisplayPrivacy,
        Self::BeginDisplayPrivacy,
        Self::CancelDisplayPrivacy,
        Self::DisplayPrivacyDisclosure,
        Self::EndWithoutSaving,
        Self::ContinueMeeting,
        Self::EndSaveTranscriptText,
        Self::EndSaveTranscriptMarkdown,
        Self::EndSaveSummaryText,
        Self::EndSaveSummaryMarkdown,
        Self::WindowFeedback,
        Self::ResumeMicrophone,
        Self::ResumeSystemAudio,
        Self::ExpandMeeting,
        Self::CollapseMeeting,
        Self::OfferEndMeeting,
        Self::PauseMeeting,
        Self::ResumeMeeting,
        Self::RevokeCloudSpeech,
        Self::CloudSpeechStatus,
        Self::ChooseLocalParakeet,
        Self::ChooseLocalWhisperFast,
        Self::ChooseLocalWhisperQuality,
    ];

    fn action(self) -> Option<QuickAction> {
        match self {
            Self::Hint => Some(QuickAction::Hint),
            Self::Say => Some(QuickAction::Say),
            Self::Clarify => Some(QuickAction::Clarify),
            Self::Summary => Some(QuickAction::Summary),
            _ => None,
        }
    }

    pub(super) fn next_answer_language(self) -> Option<&'static str> {
        match self {
            Self::NextAnswerLanguageEnglish => Some("English"),
            Self::NextAnswerLanguageRussian => Some("Russian"),
            _ => None,
        }
    }

    fn meeting_panel_button(self) -> bool {
        matches!(
            self,
            Self::ExpandMeeting
                | Self::CollapseMeeting
                | Self::OfferEndMeeting
                | Self::PauseMeeting
                | Self::ResumeMeeting
                | Self::RevokeCloudSpeech
        )
    }

    fn retry_source(self) -> Option<AudioSource> {
        match self {
            Self::ResumeMicrophone => Some(AudioSource::LocalUser),
            Self::ResumeSystemAudio => Some(AudioSource::SystemAudio),
            _ => None,
        }
    }

    fn id(self, generation: u64) -> NodeId {
        NodeId(generation * (NODE_COUNT as u64 + 1) + self as u64 + 1)
    }

    fn setup_button(self) -> bool {
        self.settings_section().is_some()
            || self.whisper_language().is_some()
            || self.next_answer_language().is_some()
            || matches!(
                self,
                Self::Language
                    | Self::VerifyModel
                    | Self::DownloadModel
                    | Self::RetryModel
                    | Self::CancelModel
                    | Self::ChooseLocalParakeet
                    | Self::ChooseLocalWhisperFast
                    | Self::ChooseLocalWhisperQuality
                    | Self::ConnectAnswers
                    | Self::BackFromAnswers
                    | Self::StartMeeting
                    | Self::WelcomeLanguage
                    | Self::WelcomeLocal
                    | Self::WelcomeConnectAnswers
                    | Self::CancelSpeechConsent
                    | Self::ConfirmSpeechConsent
                    | Self::OpenSettings
                    | Self::CloseSettings
                    | Self::SaveDiagnosticReport
                    | Self::PrepareDisplayPrivacy
                    | Self::BeginDisplayPrivacy
                    | Self::CancelDisplayPrivacy
            )
    }

    fn end_button(self) -> bool {
        matches!(self, Self::EndWithoutSaving | Self::ContinueMeeting)
            || self.meeting_export().is_some()
    }

    pub(super) fn meeting_export(self) -> Option<(MeetingFile, bool)> {
        match self {
            Self::EndSaveTranscriptText => Some((MeetingFile::Transcript, false)),
            Self::EndSaveTranscriptMarkdown => Some((MeetingFile::Transcript, true)),
            Self::EndSaveSummaryText => Some((MeetingFile::Summary, false)),
            Self::EndSaveSummaryMarkdown => Some((MeetingFile::Summary, true)),
            _ => None,
        }
    }

    fn settings_section(self) -> Option<Section> {
        match self {
            Self::SettingsAudio => Some(Section::Audio),
            Self::SettingsAnswers => Some(Section::Answers),
            Self::SettingsContext => Some(Section::Context),
            Self::SettingsInterface => Some(Section::Interface),
            Self::SettingsPrivacy => Some(Section::Privacy),
            Self::SettingsDiagnostics => Some(Section::Diagnostics),
            _ => None,
        }
    }

    pub(super) fn whisper_language(self) -> Option<&'static str> {
        match self {
            Self::WhisperLanguageAuto => Some("auto"),
            Self::WhisperLanguageEnglish => Some("en"),
            Self::WhisperLanguageRussian => Some("ru"),
            _ => None,
        }
    }
}

impl From<QuickAction> for Target {
    fn from(action: QuickAction) -> Self {
        match action {
            QuickAction::Hint => Self::Hint,
            QuickAction::Say => Self::Say,
            QuickAction::Clarify => Self::Clarify,
            QuickAction::Summary => Self::Summary,
        }
    }
}

#[derive(Clone)]
enum MeetingIdentity {
    Session(Uuid),
    // The worker can cancel cloud startup before assigning a session ID.
    StartingCloud(std::sync::Weak<Meeting>),
}

impl MeetingIdentity {
    fn session(&self) -> Option<Uuid> {
        match self {
            Self::Session(session) => Some(*session),
            Self::StartingCloud(_) => None,
        }
    }
}

impl PartialEq for MeetingIdentity {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Session(old), Self::Session(new)) => old == new,
            (Self::StartingCloud(old), Self::StartingCloud(new)) => old.ptr_eq(new),
            _ => false,
        }
    }
}

impl Eq for MeetingIdentity {}

#[derive(Clone, PartialEq, Eq)]
struct MeetingScope {
    identity: MeetingIdentity,
    compact: bool,
    can_invoke: bool,
    can_control_panel: bool,
    pause_phase: Option<SessionPhase>,
    cloud_revoke_phase: Option<SessionPhase>,
    prepare_display_privacy: bool,
    retry_microphone: bool,
    retry_system_audio: bool,
    next_answer_language: Option<String>,
    next_whisper_language: Option<WhisperLanguageSelection>,
}

impl MeetingScope {
    fn allows_panel_button(&self, target: Target) -> bool {
        self.can_control_panel
            && match target {
                Target::RevokeCloudSpeech => self.cloud_revoke_phase.is_some(),
                _ if self.identity.session().is_none() => false,
                Target::ExpandMeeting => self.compact,
                Target::CollapseMeeting => !self.compact,
                Target::OfferEndMeeting => true,
                Target::PauseMeeting => {
                    !self.compact && self.pause_phase == Some(SessionPhase::Running)
                }
                Target::ResumeMeeting => {
                    !self.compact && self.pause_phase == Some(SessionPhase::Paused)
                }
                _ => false,
            }
    }

    fn can_retry_source(&self, source: AudioSource) -> bool {
        match source {
            AudioSource::LocalUser => self.retry_microphone,
            AudioSource::SystemAudio => self.retry_system_audio,
        }
    }
}

#[derive(Clone, PartialEq)]
enum Scope {
    Meeting(MeetingScope),
    Setup(Box<setup::Scope>),
    EndDialog {
        session: Uuid,
        generation: u64,
        saving: bool,
        transcript_available: bool,
        summary_available: bool,
    },
}

impl Scope {
    fn allows_end(&self, target: Target) -> bool {
        let Self::EndDialog {
            saving: false,
            transcript_available,
            summary_available,
            ..
        } = self
        else {
            return false;
        };
        match target.meeting_export() {
            Some((MeetingFile::Transcript, _)) => *transcript_available,
            Some((MeetingFile::Summary, _)) => *summary_available,
            None => target.end_button(),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Invocation {
    Meeting {
        compact: bool,
        action: QuickAction,
    },
    MeetingPanel(Target),
    ResumeFailedSource {
        session: Uuid,
        source: AudioSource,
    },
    AnswerLanguage {
        owner: AnswerLanguageOwner,
        expected: String,
        selected: &'static str,
    },
    NextWhisperLanguage {
        session: Uuid,
        expected: WhisperLanguageSelection,
        selected: &'static str,
    },
    Setup(Target),
    EndWithoutSaving,
    ContinueMeeting,
    SaveMeetingFile {
        kind: MeetingFile,
        markdown: bool,
    },
}

#[derive(PartialEq)]
struct Sample {
    bounds: Rect,
    label: String,
    value: Option<String>,
}

struct Published {
    scope: Option<Scope>,
    generation: u64,
    samples: [Option<Sample>; NODE_COUNT],
}

fn empty_samples() -> [Option<Sample>; NODE_COUNT] {
    std::array::from_fn(|_| None)
}

impl Default for Published {
    fn default() -> Self {
        Self {
            scope: None,
            generation: 0,
            samples: empty_samples(),
        }
    }
}

impl Published {
    fn update(&mut self, scope: Option<Scope>, samples: [Option<Sample>; NODE_COUNT]) -> bool {
        if self.scope == scope && self.samples == samples {
            return false;
        }
        let same_labels = |includes: fn(Target) -> bool| {
            Target::ALL
                .into_iter()
                .filter(|target| includes(*target))
                .all(|target| {
                    let index = target as usize;
                    self.samples[index].as_ref().map(|sample| &sample.label)
                        == samples[index].as_ref().map(|sample| &sample.label)
                })
        };
        let same_generation = match (&self.scope, &scope) {
            (Some(Scope::Meeting(old)), Some(Scope::Meeting(new))) => {
                old.identity == new.identity
                    && old.compact == new.compact
                    && old.can_control_panel == new.can_control_panel
                    && old.pause_phase == new.pause_phase
                    && old.cloud_revoke_phase == new.cloud_revoke_phase
                    && old.retry_microphone == new.retry_microphone
                    && old.retry_system_audio == new.retry_system_audio
                    && old.next_answer_language == new.next_answer_language
                    && old.next_whisper_language == new.next_whisper_language
                    && same_labels(|target| {
                        target.meeting_panel_button() || target.whisper_language().is_some()
                    })
            }
            (Some(old @ Scope::EndDialog { .. }), Some(new @ Scope::EndDialog { .. })) => {
                old == new
            }
            (Some(Scope::Setup(old)), Some(Scope::Setup(new))) => {
                old == new && same_labels(Target::setup_button)
            }
            _ => false,
        };
        if !same_generation {
            self.generation += 1;
        }
        self.scope = scope;
        self.samples = samples;
        true
    }

    fn tree(&self) -> TreeUpdate {
        let mut root = Node::new(Role::Window);
        root.set_label(match &self.scope {
            Some(Scope::Setup(scope)) => scope.settings_title().unwrap_or("Freely"),
            _ => "Freely",
        });
        let mut children = Vec::new();
        if let Some(scope) = &self.scope {
            for (target, sample) in Target::ALL.into_iter().zip(&self.samples) {
                let Some(sample) = sample else { continue };
                let mut node = Node::new(match target {
                    Target::Status
                    | Target::ModelStatus
                    | Target::WindowFeedback
                    | Target::NextAnswerLanguageStatus
                    | Target::WhisperLanguageStatus
                    | Target::CloudSpeechStatus
                    | Target::DiagnosticReportStatus => Role::Status,
                    Target::CompactElapsedTime
                    | Target::CompactMicrophone
                    | Target::CompactComputerAudio
                    | Target::Answer
                    | Target::WelcomeIntro
                    | Target::SpeechConsentDisclosure
                    | Target::DiagnosticReportDisclosure
                    | Target::DisplayPrivacyDisclosure => Role::Label,
                    _ => Role::Button,
                });
                node.set_label(sample.label.clone());
                node.set_bounds(sample.bounds);
                if let Some(value) = &sample.value {
                    // Narrator reads the Name of read-only text controls.
                    node.set_label(value.clone());
                    node.set_description(sample.label.clone());
                    node.set_value(value.clone());
                } else if node.role() == Role::Label {
                    // AccessKit puts a Label's value in UI Automation's Name.
                    node.set_value(sample.label.clone());
                }
                if matches!(
                    target,
                    Target::Status
                        | Target::WindowFeedback
                        | Target::NextAnswerLanguageStatus
                        | Target::WhisperLanguageStatus
                        | Target::CloudSpeechStatus
                        | Target::DiagnosticReportStatus
                ) {
                    node.set_live(Live::Polite);
                }
                if target.action().is_some()
                    || target.setup_button()
                    || target.end_button()
                    || target.meeting_panel_button()
                    || target.retry_source().is_some()
                {
                    if match scope {
                        Scope::Meeting(scope) => {
                            scope.can_invoke && target.action().is_some()
                                || scope.allows_panel_button(target)
                                || (target == Target::PrepareDisplayPrivacy
                                    && scope.prepare_display_privacy)
                                || target
                                    .retry_source()
                                    .is_some_and(|source| scope.can_retry_source(source))
                                || (target.next_answer_language().is_some()
                                    && scope.next_answer_language.is_some())
                                || (target.whisper_language().is_some()
                                    && scope.next_whisper_language.is_some())
                        }
                        Scope::Setup(scope) => scope.allows(target),
                        Scope::EndDialog { .. } => scope.allows_end(target),
                    } {
                        // The Windows adapter exposes AccessKit Click as UIA Invoke.
                        node.add_action(Action::Click);
                    } else {
                        node.set_disabled();
                    }
                }
                children.push((target.id(self.generation), node));
            }
        }
        root.set_children(children.iter().map(|(id, _)| *id).collect::<Vec<_>>());
        children.push((ROOT, root));
        TreeUpdate {
            nodes: children,
            tree: Some(TreeInfo::new(ROOT)),
            tree_id: TreeId::ROOT,
            // Nothing in this projection replaces GPUI's keyboard focus path.
            focus: ROOT,
        }
    }

    fn invoke(&self, target: NodeId, current: &Scope) -> Option<Invocation> {
        let item = Target::ALL
            .into_iter()
            .zip(&self.samples)
            .find(|(item, sample)| sample.is_some() && item.id(self.generation) == target)?
            .0;
        match (self.scope.as_ref()?, current) {
            (Scope::Meeting(previous), Scope::Meeting(current))
                if current.identity == previous.identity =>
            {
                if item.meeting_panel_button() {
                    return (previous.compact == current.compact
                        && previous.allows_panel_button(item)
                        && current.allows_panel_button(item)
                        && (item != Target::RevokeCloudSpeech
                            || previous.cloud_revoke_phase == current.cloud_revoke_phase))
                        .then_some(Invocation::MeetingPanel(item));
                }
                let session = current.identity.session()?;
                if item == Target::PrepareDisplayPrivacy {
                    return (current.prepare_display_privacy && previous.prepare_display_privacy)
                        .then_some(Invocation::Setup(item));
                }
                if let Some(source) = item.retry_source() {
                    return (current.can_retry_source(source) && previous.can_retry_source(source))
                        .then_some(Invocation::ResumeFailedSource { session, source });
                }
                if let Some(selected) = item.next_answer_language() {
                    let expected = current.next_answer_language.as_ref()?;
                    return (previous.next_answer_language.as_ref() == Some(expected)).then(|| {
                        Invocation::AnswerLanguage {
                            owner: AnswerLanguageOwner::Meeting(session),
                            expected: expected.clone(),
                            selected,
                        }
                    });
                }
                if let Some(selected) = item.whisper_language() {
                    let expected = current.next_whisper_language.as_ref()?;
                    return (previous.next_whisper_language.as_ref() == Some(expected)).then(
                        || Invocation::NextWhisperLanguage {
                            session,
                            expected: expected.clone(),
                            selected,
                        },
                    );
                }
                if !current.can_invoke || !previous.can_invoke {
                    return None;
                }
                let action = item.action()?;
                (!current.compact || action == QuickAction::Hint).then_some(Invocation::Meeting {
                    compact: current.compact,
                    action,
                })
            }
            (Scope::Setup(previous), Scope::Setup(current))
                if previous == current && current.allows(item) =>
            {
                if let Some(selected) = item.next_answer_language() {
                    let (window, expected) = current.answer_language()?;
                    Some(Invocation::AnswerLanguage {
                        owner: AnswerLanguageOwner::Settings(window),
                        expected: expected.to_owned(),
                        selected,
                    })
                } else {
                    Some(Invocation::Setup(item))
                }
            }
            (previous @ Scope::EndDialog { .. }, current @ Scope::EndDialog { .. })
                if previous == current && current.allows_end(item) =>
            {
                match item {
                    Target::EndWithoutSaving => Some(Invocation::EndWithoutSaving),
                    Target::ContinueMeeting => Some(Invocation::ContinueMeeting),
                    _ => item
                        .meeting_export()
                        .map(|(kind, markdown)| Invocation::SaveMeetingFile { kind, markdown }),
                }
            }
            _ => None,
        }
    }
}

struct Activation {
    hwnd: HWND,
    published: Rc<RefCell<Published>>,
}

impl ActivationHandler for Activation {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        Some(if is_visible(self.hwnd) {
            self.published.borrow().tree()
        } else {
            Published::default().tree()
        })
    }
}

struct Invoke(mpsc::Sender<NodeId>);

impl ActionHandler for Invoke {
    fn do_action(&mut self, request: ActionRequest) {
        if request.action == Action::Click && request.target_tree == TreeId::ROOT {
            // UI Automation may call this off the window thread.
            let _ = self.0.try_send(request.target_node);
        }
    }
}

pub(super) struct Bridge {
    hwnd: HWND,
    visible: Cell<bool>,
    adapter: RefCell<SubclassingAdapter>,
    published: Rc<RefCell<Published>>,
    frame_revision: Cell<u64>,
    published_revision: Cell<u64>,
}

impl Drop for Bridge {
    fn drop(&mut self) {
        super::close_trace::mark("accesskit-adapter-dropping");
    }
}

impl Bridge {
    pub(super) fn attach(window: &Window, cx: &mut Context<SetupWindow>) -> Option<Rc<Self>> {
        let RawWindowHandle::Win32(raw) = HasWindowHandle::window_handle(window).ok()?.as_raw()
        else {
            return None;
        };
        let hwnd = HWND(raw.hwnd.get() as *mut _);
        if unsafe { IsWindowVisible(hwnd) }.as_bool() {
            return None;
        }
        let published = Rc::new(RefCell::new(Published::default()));
        let (send, mut requests) = mpsc::channel(8);
        let adapter = SubclassingAdapter::new(
            hwnd,
            Activation {
                hwnd,
                published: published.clone(),
            },
            Invoke(send),
        );
        let bridge = Rc::new(Self {
            hwnd,
            visible: Cell::new(false),
            adapter: RefCell::new(adapter),
            published,
            frame_revision: Cell::new(0),
            published_revision: Cell::new(0),
        });
        cx.spawn_in(window, async move |view, cx| {
            while let Some(target) = requests.recv().await {
                if view
                    .update_in(cx, |view, window, cx| {
                        let action = view.accessibility_scope(window, cx).and_then(|scope| {
                            let bridge = view.accessibility_bridge(window)?;
                            if !is_visible(bridge.hwnd) {
                                return None;
                            }
                            let action = bridge.published.borrow().invoke(target, &scope)?;
                            if matches!(
                                action,
                                Invocation::Setup(_)
                                    | Invocation::MeetingPanel(_)
                                    | Invocation::ResumeFailedSource { .. }
                                    | Invocation::AnswerLanguage { .. }
                                    | Invocation::NextWhisperLanguage { .. }
                                    | Invocation::EndWithoutSaving
                                    | Invocation::ContinueMeeting
                                    | Invocation::SaveMeetingFile { .. }
                            ) && (!window.is_window_active()
                                || bridge.published_revision.get() != bridge.frame_revision.get())
                            {
                                return None;
                            }
                            Some(action)
                        });
                        match action {
                            Some(Invocation::Meeting { compact: true, .. }) => {
                                view.show_hint(window, cx);
                            }
                            Some(Invocation::Meeting { action, .. }) => {
                                view.request_quick_action(action, cx);
                            }
                            Some(Invocation::MeetingPanel(target)) => {
                                view.invoke_meeting_panel_button(target, window, cx);
                            }
                            Some(Invocation::ResumeFailedSource { session, source }) => {
                                view.resume_failed_source(session, source);
                            }
                            Some(Invocation::AnswerLanguage {
                                owner,
                                expected,
                                selected,
                            }) => {
                                view.choose_answer_language(owner, &expected, selected, window, cx)
                            }
                            Some(Invocation::NextWhisperLanguage {
                                session,
                                expected,
                                selected,
                            }) => view.choose_next_whisper_language(
                                session, &expected, selected, window, cx,
                            ),
                            Some(Invocation::Setup(action)) => {
                                setup::invoke(action, view, window, cx)
                            }
                            Some(Invocation::EndWithoutSaving) => view.end_meeting(cx),
                            Some(Invocation::ContinueMeeting) => view.continue_meeting(window, cx),
                            Some(Invocation::SaveMeetingFile { kind, markdown }) => {
                                view.save_meeting_file(kind, markdown, true, cx);
                            }
                            None => {}
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        Some(bridge)
    }

    fn next_frame(&self) -> u64 {
        let revision = self.frame_revision.get() + 1;
        self.frame_revision.set(revision);
        revision
    }

    pub(super) fn retire(&self) {
        self.next_frame();
        self.publish(None, empty_samples());
    }

    pub(super) fn sync_visibility(&self) -> bool {
        let visible = is_visible(self.hwnd);
        let changed = self.visible.replace(visible) != visible;
        if changed && !visible {
            self.retire();
        }
        changed
    }

    fn publish(&self, scope: Option<Scope>, samples: [Option<Sample>; NODE_COUNT]) {
        self.published_revision.set(self.frame_revision.get());
        let (scope, samples) = if scope.is_some() && !is_visible(self.hwnd) {
            (None, empty_samples())
        } else {
            (scope, samples)
        };
        if self.published.borrow_mut().update(scope, samples) {
            // Do not hold either RefCell borrow when raising events.
            let events = self
                .adapter
                .borrow_mut()
                .update_if_active(|| self.published.borrow().tree());
            if let Some(events) = events {
                events.raise();
            }
        }
    }
}

fn is_visible(hwnd: HWND) -> bool {
    unsafe { IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() }
}

impl SetupWindow {
    pub(super) fn invoke_meeting_panel_button(
        &mut self,
        target: Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(
            target,
            Target::PauseMeeting | Target::ResumeMeeting | Target::RevokeCloudSpeech
        ) && (!self.primary_window(window)
            || self.display_ui_hidden()
            || self.native_dialog_open()
            || self.settings_window.is_some()
            || self
                .display_share
                .as_ref()
                .is_some_and(|owner| owner.confirming))
        {
            return;
        }
        match target {
            Target::ExpandMeeting => self.expand_meeting(window, cx),
            Target::CollapseMeeting => self.collapse_meeting(window, cx),
            Target::OfferEndMeeting => self.offer_end(window, cx),
            Target::PauseMeeting => self.pause_or_resume(SessionPhase::Running),
            Target::ResumeMeeting => self.pause_or_resume(SessionPhase::Paused),
            Target::RevokeCloudSpeech => self.revoke_cloud_speech(cx),
            _ => {}
        }
    }

    fn accessibility_bridge(&self, window: &Window) -> Option<&Rc<Bridge>> {
        if self.primary_window(window) {
            self.accessibility.as_ref()
        } else {
            self.settings_for_window(window)
                .map(|settings| &settings.accessibility)
        }
    }

    fn accessibility_scope(&self, window: &Window, cx: &Context<Self>) -> Option<Scope> {
        if self.display_ui_hidden()
            || self.hint_shortcut_editor.is_some()
            || !self.settings_accepts_control(window)
        {
            return None;
        }
        if let Some(generation) = self
            .display_share
            .as_ref()
            .and_then(|owner| owner.confirmation_generation())
        {
            return setup::Scope::display_privacy(self, window, generation)
                .map(|scope| Scope::Setup(Box::new(scope)));
        }
        if let Some(settings) = self.settings_for_window(window) {
            return setup::Scope::settings(self, settings)
                .map(|scope| Scope::Setup(Box::new(scope)));
        }
        if !self.primary_window(window) || self.settings_window.is_some() {
            return None;
        }
        let desktop = self.desktop.as_ref()?;
        let Some(live) = desktop.meeting.as_ref() else {
            return setup::Scope::current(self, cx).map(|scope| Scope::Setup(Box::new(scope)));
        };
        if live.confirm_end {
            return Some(Scope::EndDialog {
                session: live.status.session_id?,
                generation: live.end_dialog_generation,
                saving: live.saving,
                transcript_available: live.can_export(MeetingFile::Transcript),
                summary_available: live.can_export(MeetingFile::Summary),
            });
        }
        if live.saving {
            return None;
        }
        let identity = match live.status.session_id {
            Some(session) => MeetingIdentity::Session(session),
            None if live.cloud_speech_active || live.cloud_speech_revoked => {
                MeetingIdentity::StartingCloud(std::sync::Arc::downgrade(&live.meeting))
            }
            None => return None,
        };
        let established = identity.session().is_some();
        Some(Scope::Meeting(MeetingScope {
            identity,
            compact: live.is_compact(),
            can_control_panel: !desktop.stopping && !self.native_dialog_open(),
            pause_phase: live.pause_control_phase(),
            cloud_revoke_phase: live.can_revoke_cloud_speech().then_some(live.status.phase),
            can_invoke: established
                && live.has_answers
                && matches!(
                    live.status.phase,
                    SessionPhase::Running | SessionPhase::Recovering
                )
                && !live.screen_control.blocks_questions(),
            prepare_display_privacy: established && self.primary_privacy_control_visible(),
            retry_microphone: live.failed_source_session(AudioSource::LocalUser).is_some(),
            retry_system_audio: live
                .failed_source_session(AudioSource::SystemAudio)
                .is_some(),
            next_answer_language: self
                .next_answer_language()
                .map(|(_, language)| language.to_owned()),
            next_whisper_language: self.next_whisper_language().map(|(_, model, language)| {
                WhisperLanguageSelection {
                    model: model.clone(),
                    language: language.to_owned(),
                }
            }),
        }))
    }

    pub(super) fn accessibility_frame(&self, window: &Window, cx: &Context<Self>) -> Option<Frame> {
        let bridge = self.accessibility_bridge(window)?;
        Some(Frame(Rc::new(FrameState {
            bridge: Rc::downgrade(bridge),
            revision: bridge.next_frame(),
            scope: self.accessibility_scope(window, cx),
            samples: RefCell::new(empty_samples()),
            scheduled: Cell::new(false),
        })))
    }
}

pub(super) struct Frame(Rc<FrameState>);

struct FrameState {
    bridge: Weak<Bridge>,
    revision: u64,
    scope: Option<Scope>,
    samples: RefCell<[Option<Sample>; NODE_COUNT]>,
    scheduled: Cell<bool>,
}

impl Frame {
    pub(super) fn marker(
        &self,
        target: Target,
        label: String,
        value: Option<String>,
    ) -> impl IntoElement + use<> {
        self.canvas(Some((target, label, value)))
    }

    pub(super) fn flush_marker(&self) -> impl IntoElement + use<> {
        self.canvas(None)
    }

    fn canvas(&self, fields: Option<(Target, String, Option<String>)>) -> impl IntoElement + use<> {
        let frame = self.0.clone();
        canvas(
            move |bounds, window, cx| {
                if let Some((target, label, value)) = fields.filter(|_| frame.scope.is_some()) {
                    let bounds = bounds.intersect(&window.content_mask().bounds);
                    if bounds.size.width > px(0.0) && bounds.size.height > px(0.0) {
                        // UIA positions are physical pixels relative to the HWND client origin.
                        let scale = f64::from(window.scale_factor());
                        let x = f64::from(f32::from(bounds.origin.x)) * scale;
                        let y = f64::from(f32::from(bounds.origin.y)) * scale;
                        let width = f64::from(f32::from(bounds.size.width)) * scale;
                        let height = f64::from(f32::from(bounds.size.height)) * scale;
                        frame.samples.borrow_mut()[target as usize] = Some(Sample {
                            bounds: Rect::new(x, y, x + width, y + height),
                            label,
                            value,
                        });
                    }
                }
                if !frame.scheduled.replace(true) {
                    window.defer(cx, move |_, _| {
                        if let Some(bridge) = frame.bridge.upgrade() {
                            if bridge.frame_revision.get() == frame.revision {
                                let samples = frame.samples.replace(empty_samples());
                                bridge.publish(frame.scope.clone(), samples);
                            }
                        }
                    });
                }
            },
            |_, (), _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_core::{
        AnswerLifecycle, AnswerPresentation, GenerationId, GenerationIdentity, QuestionState,
        SessionEpoch,
    };
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

    #[test]
    fn remembered_uia_action_cannot_invoke_after_hide_or_session_change() {
        let meeting = MeetingScope {
            identity: MeetingIdentity::Session(Uuid::new_v4()),
            compact: false,
            can_invoke: true,
            can_control_panel: true,
            pause_phase: None,
            cloud_revoke_phase: None,
            prepare_display_privacy: false,
            retry_microphone: false,
            retry_system_audio: false,
            next_answer_language: None,
            next_whisper_language: None,
        };
        let scope = Scope::Meeting(meeting.clone());
        let invoke_hint = Some(Invocation::Meeting {
            compact: false,
            action: QuickAction::Hint,
        });
        let hint = || {
            let mut samples = empty_samples();
            samples[Target::Hint as usize] = Some(Sample {
                bounds: Rect::new(1., 2., 8., 9.),
                label: "Hint".to_owned(),
                value: None,
            });
            samples
        };
        let mut published = Published::default();
        assert!(published.update(Some(scope.clone()), hint()));
        let action = Target::Hint.id(published.generation);
        assert_eq!(published.invoke(action, &scope), invoke_hint);
        let new_scope = Scope::Meeting(MeetingScope {
            identity: MeetingIdentity::Session(Uuid::new_v4()),
            ..meeting
        });
        assert_eq!(published.invoke(action, &new_scope), None);
        assert!(published.update(None, empty_samples()));
        assert_eq!(published.tree().nodes.len(), 1);
        assert_eq!(published.invoke(action, &scope), None);
        assert!(published.update(Some(scope.clone()), hint()));
        assert_eq!(published.invoke(action, &scope), None);
        assert_eq!(
            published.invoke(Target::Hint.id(published.generation), &scope),
            invoke_hint,
        );
    }

    fn one_sample(target: Target, label: &str, bounds: Rect) -> [Option<Sample>; NODE_COUNT] {
        let mut samples = empty_samples();
        samples[target as usize] = Some(Sample {
            bounds,
            label: label.to_owned(),
            value: None,
        });
        samples
    }

    #[test]
    fn partial_answer_remains_readable_after_streaming_stops() {
        let scope = Scope::Meeting(MeetingScope {
            identity: MeetingIdentity::Session(Uuid::new_v4()),
            compact: false,
            can_invoke: true,
            can_control_panel: true,
            pause_phase: None,
            cloud_revoke_phase: None,
            prepare_display_privacy: false,
            retry_microphone: false,
            retry_system_audio: false,
            next_answer_language: None,
            next_whisper_language: None,
        });
        let samples = |answer: &AnswerState| {
            let mut samples = empty_samples();
            samples[Target::Answer as usize] = readable_answer_text(answer).map(|text| Sample {
                bounds: Rect::new(1., 2., 120., 22.),
                label: "Answer".into(),
                value: Some(text.to_owned()),
            });
            samples
        };

        for ending in [AnswerLifecycle::Interrupted, AnswerLifecycle::Cancelled] {
            let question = QuestionState::manual("How do we know?");
            let identity = GenerationIdentity {
                session_epoch: SessionEpoch::new(1),
                generation_id: GenerationId::from_uuid(Uuid::new_v4()),
                question_id: question.id,
                question_revision: question.revision,
            };
            let mut presentation = AnswerPresentation::default();
            presentation.begin(identity, question);
            assert!(presentation.append(" ", identity));
            let mut published = Published::default();
            published.update(
                Some(scope.clone()),
                samples(presentation.displayed().unwrap()),
            );
            let answer_id = Target::Answer.id(published.generation);
            assert!(published
                .tree()
                .nodes
                .iter()
                .all(|(id, _)| *id != answer_id));

            for delta in ["Measure", " twice."] {
                assert!(presentation.append(delta, identity));
                published.update(
                    Some(scope.clone()),
                    samples(presentation.displayed().unwrap()),
                );
                let tree = published.tree();
                let node = &tree
                    .nodes
                    .iter()
                    .find(|(id, _)| *id == answer_id)
                    .unwrap()
                    .1;
                assert_eq!(
                    node.value(),
                    Some(presentation.displayed().unwrap().text.as_str())
                );
                assert_eq!(node.role(), Role::Label);
                assert!(node.live().is_none());
                assert!(!node.supports_action(Action::Click));
                assert_eq!(tree.focus, ROOT);
            }

            assert!(presentation.finish(identity, ending, None, None));
            published.update(
                Some(scope.clone()),
                samples(presentation.displayed().unwrap()),
            );
            let tree = published.tree();
            let node = &tree
                .nodes
                .iter()
                .find(|(id, _)| *id == answer_id)
                .unwrap()
                .1;
            assert_eq!(node.value(), Some(" Measure twice."));
            assert!(published.update(None, empty_samples()));
            assert_eq!(published.tree().nodes.len(), 1);
        }
    }

    #[test]
    fn compact_audio_and_elapsed_text_are_read_only_and_keep_their_node_ids() {
        let scope = Scope::Meeting(MeetingScope {
            identity: MeetingIdentity::Session(Uuid::new_v4()),
            compact: true,
            can_invoke: false,
            can_control_panel: true,
            pause_phase: None,
            cloud_revoke_phase: None,
            prepare_display_privacy: false,
            retry_microphone: false,
            retry_system_audio: false,
            next_answer_language: None,
            next_whisper_language: None,
        });
        let samples = |elapsed: &str| {
            let mut samples = empty_samples();
            for (target, label, value) in [
                (Target::CompactElapsedTime, "Elapsed time", Some(elapsed)),
                (Target::CompactMicrophone, "Microphone · No audio", None),
                (
                    Target::CompactComputerAudio,
                    "Computer audio",
                    Some("Meeting app · Low level"),
                ),
            ] {
                samples[target as usize] = Some(Sample {
                    bounds: Rect::new(1., 2., 120., 22.),
                    label: label.into(),
                    value: value.map(str::to_owned),
                });
            }
            samples
        };
        let mut published = Published::default();
        published.update(Some(scope.clone()), samples("12:48"));
        let generation = published.generation;
        published.update(Some(scope.clone()), samples("12:49"));
        assert_eq!(published.generation, generation);

        let tree = published.tree();
        for (target, text) in [
            (Target::CompactElapsedTime, "12:49"),
            (Target::CompactMicrophone, "Microphone · No audio"),
            (Target::CompactComputerAudio, "Meeting app · Low level"),
        ] {
            let id = target.id(generation);
            let node = &tree.nodes.iter().find(|(node, _)| *node == id).unwrap().1;
            assert_eq!(node.role(), Role::Label);
            assert_eq!(node.value(), Some(text));
            assert!(!node.supports_action(Action::Click));
            assert_eq!(published.invoke(id, &scope), None);
        }
    }

    #[test]
    fn meeting_panel_buttons_follow_the_current_layout_and_session() {
        let meeting = MeetingScope {
            identity: MeetingIdentity::Session(Uuid::new_v4()),
            compact: true,
            can_invoke: false,
            can_control_panel: true,
            pause_phase: None,
            cloud_revoke_phase: None,
            prepare_display_privacy: false,
            retry_microphone: false,
            retry_system_audio: false,
            next_answer_language: None,
            next_whisper_language: None,
        };
        let compact = Scope::Meeting(meeting.clone());
        let expanded = Scope::Meeting(MeetingScope {
            compact: false,
            ..meeting.clone()
        });
        let suspended = Scope::Meeting(MeetingScope {
            can_control_panel: false,
            ..meeting.clone()
        });
        let other_meeting = Scope::Meeting(MeetingScope {
            identity: MeetingIdentity::Session(Uuid::new_v4()),
            ..meeting
        });
        let end_dialog = Scope::EndDialog {
            session: Uuid::new_v4(),
            generation: 1,
            saving: false,
            transcript_available: false,
            summary_available: false,
        };
        let samples = |target| one_sample(target, "Meeting control", Rect::new(1., 2., 8., 9.));
        let mut published = Published::default();
        for (target, scope, other_layout) in [
            (Target::ExpandMeeting, &compact, &expanded),
            (Target::CollapseMeeting, &expanded, &compact),
            (Target::OfferEndMeeting, &expanded, &compact),
        ] {
            assert!(published.update(Some(scope.clone()), samples(target)));
            let id = target.id(published.generation);
            assert_eq!(
                published.invoke(id, scope),
                Some(Invocation::MeetingPanel(target))
            );
            for stale in [other_layout, &suspended, &other_meeting, &end_dialog] {
                assert_eq!(published.invoke(id, stale), None);
            }
            published.update(Some(other_layout.clone()), empty_samples());
            published.update(Some(scope.clone()), samples(target));
            assert_eq!(published.invoke(id, scope), None);
        }
    }

    #[test]
    fn live_pause_and_resume_use_distinct_phase_bound_ui_actions() {
        let running = MeetingScope {
            identity: MeetingIdentity::Session(Uuid::new_v4()),
            compact: false,
            can_invoke: false,
            can_control_panel: true,
            pause_phase: Some(SessionPhase::Running),
            cloud_revoke_phase: None,
            prepare_display_privacy: false,
            retry_microphone: false,
            retry_system_audio: false,
            next_answer_language: None,
            next_whisper_language: None,
        };
        let paused = Scope::Meeting(MeetingScope {
            pause_phase: Some(SessionPhase::Paused),
            ..running.clone()
        });
        let running = Scope::Meeting(running);
        let bounds = Rect::new(1., 2., 80., 24.);
        let mut published = Published::default();
        published.update(
            Some(running.clone()),
            one_sample(Target::PauseMeeting, "Pause", bounds),
        );
        let pause = Target::PauseMeeting.id(published.generation);
        assert_eq!(
            published.invoke(pause, &running),
            Some(Invocation::MeetingPanel(Target::PauseMeeting))
        );
        assert_eq!(published.invoke(pause, &paused), None);

        published.update(
            Some(paused.clone()),
            one_sample(Target::ResumeMeeting, "Resume", bounds),
        );
        let resume = Target::ResumeMeeting.id(published.generation);
        assert_eq!(
            published.invoke(resume, &paused),
            Some(Invocation::MeetingPanel(Target::ResumeMeeting))
        );
        assert_eq!(published.invoke(resume, &running), None);

        published.update(
            Some(running.clone()),
            one_sample(Target::PauseMeeting, "Pause", bounds),
        );
        assert_eq!(published.invoke(pause, &running), None);
    }

    #[test]
    fn stop_cloud_audio_tracks_starting_owner_and_retires_with_layout_phase_or_pending() {
        let worker = Meeting::surface_fixture();
        let other_worker = Meeting::surface_fixture();
        let preparing = MeetingScope {
            identity: MeetingIdentity::StartingCloud(Arc::downgrade(&worker)),
            compact: true,
            can_invoke: false,
            can_control_panel: true,
            pause_phase: None,
            cloud_revoke_phase: Some(SessionPhase::Preparing),
            prepare_display_privacy: false,
            retry_microphone: false,
            retry_system_audio: false,
            next_answer_language: None,
            next_whisper_language: None,
        };
        assert!(!preparing.allows_panel_button(Target::ExpandMeeting));
        let preparing_scope = Scope::Meeting(preparing.clone());
        let other = Scope::Meeting(MeetingScope {
            identity: MeetingIdentity::StartingCloud(Arc::downgrade(&other_worker)),
            ..preparing.clone()
        });
        let recovering = MeetingScope {
            identity: MeetingIdentity::Session(Uuid::new_v4()),
            cloud_revoke_phase: Some(SessionPhase::Recovering),
            ..preparing
        };
        let compact = Scope::Meeting(recovering.clone());
        let expanded = Scope::Meeting(MeetingScope {
            compact: false,
            ..recovering.clone()
        });
        let running = Scope::Meeting(MeetingScope {
            cloud_revoke_phase: Some(SessionPhase::Running),
            ..recovering.clone()
        });
        let pending = Scope::Meeting(MeetingScope {
            cloud_revoke_phase: None,
            ..recovering
        });
        let target = Target::RevokeCloudSpeech;
        let samples = || one_sample(target, "Stop cloud audio", Rect::new(1., 2., 160., 24.));
        let mut published = Published::default();
        published.update(Some(preparing_scope.clone()), samples());
        let id = target.id(published.generation);
        assert_eq!(
            published.invoke(id, &preparing_scope),
            Some(Invocation::MeetingPanel(target))
        );
        assert_eq!(published.invoke(id, &other), None);
        assert_eq!(published.invoke(id, &compact), None);

        published.update(Some(compact.clone()), samples());
        let id = target.id(published.generation);
        assert_eq!(
            published.invoke(id, &compact),
            Some(Invocation::MeetingPanel(target))
        );
        for stale in [&expanded, &running, &pending] {
            assert_eq!(published.invoke(id, stale), None);
        }
        published.update(Some(pending), empty_samples());
        published.update(Some(compact.clone()), samples());
        assert_eq!(published.invoke(id, &compact), None);
    }

    #[test]
    fn source_retry_uia_only_invokes_the_current_failed_source() {
        let meeting = MeetingScope {
            identity: MeetingIdentity::Session(Uuid::new_v4()),
            compact: false,
            can_invoke: false,
            can_control_panel: true,
            pause_phase: None,
            cloud_revoke_phase: None,
            prepare_display_privacy: false,
            retry_microphone: false,
            retry_system_audio: true,
            next_answer_language: None,
            next_whisper_language: None,
        };
        let scope = Scope::Meeting(meeting.clone());
        let restored = Scope::Meeting(MeetingScope {
            retry_system_audio: false,
            ..meeting.clone()
        });
        let target = Target::ResumeSystemAudio;
        let sample = || one_sample(target, "Resume computer audio", Rect::new(1., 2., 8., 9.));
        let mut published = Published::default();
        assert!(published.update(Some(scope.clone()), sample()));
        let id = target.id(published.generation);
        assert!(published
            .tree()
            .nodes
            .iter()
            .any(|(node_id, node)| *node_id == id && node.supports_action(Action::Click)));
        assert_eq!(
            published.invoke(id, &scope),
            Some(Invocation::ResumeFailedSource {
                session: meeting.identity.session().unwrap(),
                source: AudioSource::SystemAudio,
            })
        );
        assert_eq!(published.invoke(id, &restored), None);
        assert_eq!(
            published.invoke(
                id,
                &Scope::Meeting(MeetingScope {
                    identity: MeetingIdentity::Session(Uuid::new_v4()),
                    ..meeting
                }),
            ),
            None,
        );

        assert!(published.update(Some(restored), empty_samples()));
        assert!(published.update(Some(scope.clone()), sample()));
        assert_eq!(published.invoke(id, &scope), None);
    }

    #[test]
    fn next_answer_language_invoke_expires_with_the_session_or_rendered_choice() {
        let meeting = MeetingScope {
            identity: MeetingIdentity::Session(Uuid::new_v4()),
            compact: false,
            can_invoke: false,
            can_control_panel: true,
            pause_phase: None,
            cloud_revoke_phase: None,
            prepare_display_privacy: false,
            retry_microphone: false,
            retry_system_audio: false,
            next_answer_language: Some("English".into()),
            next_whisper_language: None,
        };
        let visible = Scope::Meeting(meeting.clone());
        let target = Target::NextAnswerLanguageRussian;
        let samples = || {
            one_sample(
                target,
                "Answer in Russian next meeting",
                Rect::new(1., 2., 180., 24.),
            )
        };
        let mut published = Published::default();
        published.update(Some(visible.clone()), samples());
        let id = target.id(published.generation);
        assert_eq!(
            published.invoke(id, &visible),
            Some(Invocation::AnswerLanguage {
                owner: AnswerLanguageOwner::Meeting(meeting.identity.session().unwrap()),
                expected: "English".into(),
                selected: "Russian",
            }),
        );

        let other = Scope::Meeting(MeetingScope {
            identity: MeetingIdentity::Session(Uuid::new_v4()),
            ..meeting.clone()
        });
        let closed = Scope::Meeting(MeetingScope {
            compact: true,
            next_answer_language: None,
            ..meeting.clone()
        });
        let changed = Scope::Meeting(MeetingScope {
            next_answer_language: Some("Russian".into()),
            ..meeting
        });
        assert_eq!(published.invoke(id, &other), None);
        assert_eq!(published.invoke(id, &closed), None);
        assert_eq!(published.invoke(id, &changed), None);
        published.update(Some(changed), samples());
        assert_eq!(published.invoke(id, &visible), None);
        published.update(Some(visible.clone()), samples());
        assert_eq!(published.invoke(id, &visible), None);
    }

    #[test]
    fn next_whisper_language_invocation_retires_hidden_or_changed_controls() {
        use freely_storage::DesktopLocalSpeechModel;

        let selection = WhisperLanguageSelection {
            model: DesktopLocalSpeechModel::Whisper {
                model_id: "whisper-base-q5_1".into(),
            },
            language: "en-US".into(),
        };
        let meeting = MeetingScope {
            identity: MeetingIdentity::Session(Uuid::new_v4()),
            compact: false,
            can_invoke: false,
            can_control_panel: true,
            pause_phase: None,
            cloud_revoke_phase: None,
            prepare_display_privacy: false,
            retry_microphone: false,
            retry_system_audio: false,
            next_answer_language: None,
            next_whisper_language: Some(selection.clone()),
        };
        let visible = Scope::Meeting(meeting.clone());
        let target = Target::WhisperLanguageRussian;
        let samples = || {
            one_sample(
                target,
                "Whisper language · Russian",
                Rect::new(1., 2., 180., 24.),
            )
        };
        let mut published = Published::default();
        published.update(Some(visible.clone()), samples());
        let id = target.id(published.generation);
        assert_eq!(
            published.invoke(id, &visible),
            Some(Invocation::NextWhisperLanguage {
                session: meeting.identity.session().unwrap(),
                expected: selection.clone(),
                selected: "ru",
            }),
        );
        let changed_language = Scope::Meeting(MeetingScope {
            next_whisper_language: Some(WhisperLanguageSelection {
                language: "en".into(),
                ..selection
            }),
            ..meeting.clone()
        });
        let other = Scope::Meeting(MeetingScope {
            identity: MeetingIdentity::Session(Uuid::new_v4()),
            ..meeting.clone()
        });
        let ineligible = Scope::Meeting(MeetingScope {
            next_whisper_language: None,
            ..meeting
        });
        assert_eq!(published.invoke(id, &changed_language), None);
        assert_eq!(published.invoke(id, &other), None);
        assert_eq!(published.invoke(id, &ineligible), None);

        published.update(Some(changed_language), samples());
        published.update(Some(visible.clone()), samples());
        assert_eq!(published.invoke(id, &visible), None);

        let id = target.id(published.generation);
        published.update(Some(visible.clone()), empty_samples());
        published.update(Some(visible.clone()), samples());
        assert_eq!(published.invoke(id, &visible), None);
        assert!(published
            .invoke(target.id(published.generation), &visible)
            .is_some());
    }

    #[test]
    fn end_dialog_controls_require_the_current_session_and_confirmation() {
        let session = Uuid::new_v4();
        let initial = Scope::EndDialog {
            session,
            generation: 1,
            saving: false,
            transcript_available: true,
            summary_available: true,
        };
        let renewed = Scope::EndDialog {
            session,
            generation: 2,
            saving: false,
            transcript_available: true,
            summary_available: true,
        };
        let different = Scope::EndDialog {
            session: Uuid::new_v4(),
            generation: 1,
            saving: false,
            transcript_available: true,
            summary_available: true,
        };
        for (target, invocation) in [
            (Target::EndWithoutSaving, Invocation::EndWithoutSaving),
            (Target::ContinueMeeting, Invocation::ContinueMeeting),
            (
                Target::EndSaveTranscriptText,
                Invocation::SaveMeetingFile {
                    kind: MeetingFile::Transcript,
                    markdown: false,
                },
            ),
            (
                Target::EndSaveTranscriptMarkdown,
                Invocation::SaveMeetingFile {
                    kind: MeetingFile::Transcript,
                    markdown: true,
                },
            ),
            (
                Target::EndSaveSummaryText,
                Invocation::SaveMeetingFile {
                    kind: MeetingFile::Summary,
                    markdown: false,
                },
            ),
            (
                Target::EndSaveSummaryMarkdown,
                Invocation::SaveMeetingFile {
                    kind: MeetingFile::Summary,
                    markdown: true,
                },
            ),
        ] {
            let samples = || one_sample(target, "End dialog action", Rect::new(1., 2., 8., 9.));
            let mut published = Published::default();
            assert!(published.update(Some(initial.clone()), samples()));
            let original = target.id(published.generation);
            assert_eq!(published.invoke(original, &initial), Some(invocation));
            assert_eq!(published.invoke(original, &different), None);
            assert_eq!(published.invoke(original, &renewed), None);
            assert!(published.update(Some(renewed.clone()), samples()));
            assert_eq!(published.invoke(original, &renewed), None);
        }
    }

    #[test]
    fn end_dialog_refuses_an_export_when_its_content_is_unavailable() {
        let session = Uuid::new_v4();
        let available = Scope::EndDialog {
            session,
            generation: 1,
            saving: false,
            transcript_available: true,
            summary_available: true,
        };
        let unavailable = Scope::EndDialog {
            session,
            generation: 1,
            saving: false,
            transcript_available: true,
            summary_available: false,
        };
        let target = Target::EndSaveSummaryText;
        let samples = || one_sample(target, "Save summary as TXT", Rect::new(1., 2., 8., 9.));
        let mut published = Published::default();
        published.update(Some(available), samples());
        assert_eq!(
            published.invoke(target.id(published.generation), &unavailable),
            None
        );
        published.update(Some(unavailable.clone()), samples());
        assert_eq!(
            published.invoke(target.id(published.generation), &unavailable),
            None
        );
    }

    #[test]
    fn end_dialog_cannot_invoke_actions_during_save() {
        let scope = Scope::EndDialog {
            session: Uuid::new_v4(),
            generation: 1,
            saving: true,
            transcript_available: true,
            summary_available: true,
        };
        assert!(!scope.allows_end(Target::EndWithoutSaving));
        assert!(!scope.allows_end(Target::EndSaveSummaryText));
    }

    #[test]
    fn display_privacy_confirmation_requires_the_current_window_and_prompt() {
        let privacy = |window, generation| {
            Scope::Setup(Box::new(setup::Scope::display_privacy_fixture(
                gpui::WindowId::from(window),
                generation,
            )))
        };
        let first = privacy(0x100000001u64, 1);
        let renewed = privacy(0x100000001u64, 2);
        let other_window = privacy(0x200000001u64, 1);
        let mut published = Published::default();
        let target = Target::BeginDisplayPrivacy;
        published.update(
            Some(first.clone()),
            one_sample(target, "Hide Freely", Rect::new(2., 4., 36., 48.)),
        );
        let id = target.id(published.generation);
        assert_eq!(
            published.invoke(id, &first),
            Some(Invocation::Setup(target))
        );
        assert_eq!(published.invoke(id, &renewed), None);
        assert_eq!(published.invoke(id, &other_window), None);
    }

    #[test]
    fn settings_navigation_is_bound_to_the_window_and_current_section() {
        let settings = |fid, section, can_navigate| {
            Scope::Setup(Box::new(setup::Scope::settings_fixture(
                gpui::WindowId::from(fid),
                section,
                can_navigate,
                None,
            )))
        };
        let first = settings(0x100000001u64, Section::Audio, true);
        let reopen = settings(0x200000001u64, Section::Audio, true);
        let changed = settings(0x100000001u64, Section::Answers, true);
        let editing = settings(0x100000001u64, Section::Audio, false);
        let target = Target::SettingsAnswers;
        let mut published = Published::default();
        published.update(
            Some(first.clone()),
            one_sample(target, "Answer models", Rect::new(2., 4., 36., 48.)),
        );
        let id = target.id(published.generation);
        assert_eq!(
            published.invoke(id, &first),
            Some(Invocation::Setup(target))
        );
        assert_eq!(published.invoke(id, &reopen), None);
        assert_eq!(published.invoke(id, &changed), None);
        assert_eq!(published.invoke(id, &editing), None);
    }

    #[test]
    fn settings_answer_language_is_bound_to_the_window_section_and_saved_value() {
        let window = gpui::WindowId::from(0x100000001u64);
        let settings = |window, section, can_navigate, language: &str| {
            let mut saved = freely_storage::DesktopSettings::default();
            saved.preferences.ai.answer_language = language.into();
            Scope::Setup(Box::new(
                setup::Scope::settings_fixture(window, section, can_navigate, None)
                    .with_saved_settings(saved),
            ))
        };
        let answers = settings(window, Section::Answers, true, "English");
        let target = Target::NextAnswerLanguageRussian;
        let samples = || {
            one_sample(
                target,
                "Answer in Russian next meeting",
                Rect::new(1., 2., 180., 24.),
            )
        };
        let mut published = Published::default();
        published.update(Some(answers.clone()), samples());
        let id = target.id(published.generation);
        assert_eq!(
            published.invoke(id, &answers),
            Some(Invocation::AnswerLanguage {
                owner: AnswerLanguageOwner::Settings(window),
                expected: "English".into(),
                selected: "Russian",
            }),
        );

        let updated = settings(window, Section::Answers, true, "Russian");
        for stale in [
            settings(
                gpui::WindowId::from(0x200000001u64),
                Section::Answers,
                true,
                "English",
            ),
            settings(window, Section::Audio, true, "English"),
            settings(window, Section::Answers, false, "English"),
            updated.clone(),
        ] {
            assert_eq!(published.invoke(id, &stale), None);
        }
        published.update(Some(updated.clone()), samples());
        assert_eq!(published.invoke(id, &updated), None);
    }

    #[cfg(feature = "whisper-local")]
    #[test]
    fn recommended_models_can_be_invoked_only_from_local_preparation() {
        use freely_storage::{CloudSpeechSettings, DesktopSettings, YandexSpeechKitRegion};

        let preparation = Scope::Setup(Box::new(setup::Scope::fixture(None, false)));
        let mut saved_settings = DesktopSettings::default();
        saved_settings.cloud_speech = Some(CloudSpeechSettings::new_yandex(
            YandexSpeechKitRegion::Kazakhstan,
            "ru-RU".into(),
            "general:rc".into(),
        ));
        let cloud = Scope::Setup(Box::new(
            setup::Scope::fixture(None, false).with_saved_settings(saved_settings),
        ));
        let settings = Scope::Setup(Box::new(setup::Scope::settings_fixture(
            gpui::WindowId::from(0x100000001u64),
            Section::Audio,
            true,
            None,
        )));
        for target in [
            Target::ChooseLocalParakeet,
            Target::ChooseLocalWhisperFast,
            Target::ChooseLocalWhisperQuality,
        ] {
            let samples = || one_sample(target, "Model choice", Rect::new(1., 2., 80., 24.));
            let mut published = Published::default();
            assert!(published.update(Some(preparation.clone()), samples()));
            let id = target.id(published.generation);
            assert_eq!(
                published.invoke(id, &preparation),
                Some(Invocation::Setup(target))
            );
            assert_eq!(published.invoke(id, &settings), None);
            assert_eq!(published.invoke(id, &cloud), None);
            assert!(published.update(Some(cloud.clone()), samples()));
            assert_eq!(
                published.invoke(target.id(published.generation), &cloud),
                None
            );
        }
    }

    #[cfg(feature = "whisper-local")]
    #[test]
    fn whisper_speech_language_invoke_is_bound_to_the_current_local_audio_settings() {
        use freely_storage::{DesktopLocalSpeechModel, DesktopSettings};

        let mut whisper = DesktopSettings::default();
        whisper.local_speech = DesktopLocalSpeechModel::Whisper {
            model_id: "whisper-base-q5_1".into(),
        };
        let settings = |window, section, can_navigate, saved: &DesktopSettings| {
            Scope::Setup(Box::new(
                setup::Scope::settings_fixture(
                    gpui::WindowId::from(window),
                    section,
                    can_navigate,
                    None,
                )
                .with_saved_settings(saved.clone()),
            ))
        };
        let window = 0x100000001u64;
        let audio = settings(window, Section::Audio, true, &whisper);
        let target = Target::WhisperLanguageRussian;
        let samples = || one_sample(target, "Russian", Rect::new(1., 2., 80., 24.));
        let mut published = Published::default();
        published.update(Some(audio.clone()), samples());
        let id = target.id(published.generation);
        assert_eq!(
            published.invoke(id, &audio),
            Some(Invocation::Setup(target))
        );
        assert_eq!(target.whisper_language(), Some("ru"));

        let mut changed = whisper.clone();
        changed.preferences.audio.speech_language = "auto".into();
        for stale in [
            settings(window, Section::Audio, false, &whisper),
            settings(window, Section::Interface, true, &whisper),
            settings(0x200000001u64, Section::Audio, true, &whisper),
            settings(window, Section::Audio, true, &DesktopSettings::default()),
            settings(window, Section::Audio, true, &changed),
        ] {
            assert_eq!(published.invoke(id, &stale), None);
        }

        let parakeet = settings(window, Section::Audio, true, &DesktopSettings::default());
        published.update(Some(parakeet.clone()), samples());
        assert_eq!(
            published.invoke(target.id(published.generation), &parakeet),
            None
        );
    }

    #[test]
    fn settings_diagnostics_retires_save_invocation_when_the_report_starts() {
        let window = gpui::WindowId::from(0x100000001u64);
        let settings = |window, section, can_navigate| {
            Scope::Setup(Box::new(setup::Scope::settings_fixture(
                window,
                section,
                can_navigate,
                None,
            )))
        };
        let diagnostics = settings(window, Section::Diagnostics, true);
        let saving = Scope::Setup(Box::new(setup::Scope::saving_diagnostic_report(
            freely_storage::DesktopSettings::default(),
            window,
        )));
        let save = Target::SaveDiagnosticReport;
        let status = Target::DiagnosticReportStatus;
        let bounds = Rect::new(1., 2., 280., 48.);
        let label = "Save diagnostic report";
        let samples = || one_sample(save, label, bounds);
        let mut published = Published::default();
        published.update(Some(diagnostics.clone()), samples());
        let id = save.id(published.generation);
        let tree = published.tree();
        let button = &tree.nodes.iter().find(|(node, _)| *node == id).unwrap().1;
        assert_eq!(button.role(), Role::Button);
        assert_eq!(button.label(), Some(label));
        assert!(button.supports_action(Action::Click));
        assert_eq!(
            published.invoke(id, &diagnostics),
            Some(Invocation::Setup(save))
        );

        for blocked in [
            settings(window, Section::Audio, true),
            settings(window, Section::Diagnostics, false),
            settings(
                gpui::WindowId::from(0x200000001u64),
                Section::Diagnostics,
                true,
            ),
            saving.clone(),
        ] {
            assert_eq!(published.invoke(id, &blocked), None);
        }

        // Even if a marker survived the transition, the saving scope never invokes it.
        let mut busy_samples = samples();
        let message = "Saving report…";
        busy_samples[status as usize] = Some(Sample {
            bounds,
            label: message.to_owned(),
            value: None,
        });
        published.update(Some(saving.clone()), busy_samples);
        let tree = published.tree();
        let reading = |target: Target| {
            let id = target.id(published.generation);
            &tree.nodes.iter().find(|(node, _)| *node == id).unwrap().1
        };
        assert!(!reading(save).supports_action(Action::Click));
        assert_eq!(reading(status).role(), Role::Status);
        assert_eq!(reading(status).label(), Some(message));
        assert!(!reading(status).supports_action(Action::Click));
        assert_eq!(
            published.invoke(save.id(published.generation), &saving),
            None
        );

        published.update(Some(diagnostics.clone()), samples());
        assert_eq!(published.invoke(id, &diagnostics), None);
    }

    #[test]
    fn settings_audio_cancel_is_bound_to_the_exact_download() {
        let settings = |download| {
            Scope::Setup(Box::new(setup::Scope::settings_fixture(
                gpui::WindowId::from(0x100000001u64),
                Section::Audio,
                true,
                Some(download),
            )))
        };
        let first = settings(Arc::new(AtomicBool::new(false)));
        let replacement = settings(Arc::new(AtomicBool::new(false)));
        let mut published = Published::default();
        let target = Target::CancelModel;
        published.update(
            Some(first.clone()),
            one_sample(target, "Cancel download", Rect::new(2., 4., 36., 48.)),
        );
        let id = target.id(published.generation);
        assert_eq!(
            published.invoke(id, &first),
            Some(Invocation::Setup(target))
        );
        assert_eq!(published.invoke(id, &replacement), None);
    }

    #[test]
    fn speech_consent_invoke_expires_when_the_prompt_reopens_or_the_route_changes() {
        let id = Uuid::from_u128(1);
        let visible = Scope::Setup(Box::new(setup::Scope::speech_consent_fixture(id, true)));
        let reopened = Scope::Setup(Box::new(setup::Scope::speech_consent_fixture(
            Uuid::from_u128(2),
            true,
        )));
        let changed = Scope::Setup(Box::new(setup::Scope::speech_consent_fixture(id, false)));
        let mut published = Published::default();
        let confirm = Target::ConfirmSpeechConsent;
        published.update(
            Some(visible.clone()),
            one_sample(
                confirm,
                "Agree and start meeting",
                Rect::new(2., 4., 36., 48.),
            ),
        );
        let first = confirm.id(published.generation);
        assert_eq!(
            published.invoke(first, &visible),
            Some(Invocation::Setup(confirm))
        );
        assert_eq!(published.invoke(first, &reopened), None);
        assert_eq!(published.invoke(first, &changed), None);
    }

    #[test]
    fn welcome_disclosure_supplies_full_read_only_uia_text() {
        let scope = Scope::Setup(Box::new(setup::Scope::welcome_fixture(
            freely_storage::InterfaceLanguage::English,
        )));
        let target = Target::WelcomeIntro;
        let text = "Welcome to Freely. Local audio stays on this PC. Cloud audio needs approval.";
        let mut published = Published::default();
        published.update(
            Some(scope.clone()),
            one_sample(target, text, Rect::new(2., 4., 280., 110.)),
        );
        let id = target.id(published.generation);
        let tree = published.tree();
        let node = &tree.nodes.iter().find(|(node, _)| *node == id).unwrap().1;
        assert_eq!(node.role(), Role::Label);
        assert_eq!(node.value(), Some(text));
        assert!(!node.supports_action(Action::Click));
        assert_eq!(published.invoke(id, &scope), None);
    }

    #[test]
    fn a_welcome_action_expires_after_a_language_or_page_change() {
        use freely_storage::InterfaceLanguage;

        let english = Scope::Setup(Box::new(setup::Scope::welcome_fixture(
            InterfaceLanguage::English,
        )));
        let russian = Scope::Setup(Box::new(setup::Scope::welcome_fixture(
            InterfaceLanguage::Russian,
        )));
        let preparation = Scope::Setup(Box::new(setup::Scope::fixture(None, true)));
        let bounds = Rect::new(2., 4., 36., 48.);
        for (target, label) in [
            (Target::WelcomeLocal, "Start with local transcription"),
            (Target::WelcomeConnectAnswers, "Connect AI"),
        ] {
            let mut published = Published::default();
            published.update(Some(english.clone()), one_sample(target, label, bounds));
            let id = target.id(published.generation);
            let tree = published.tree();
            let node = &tree.nodes.iter().find(|(node, _)| *node == id).unwrap().1;
            assert_eq!(node.label(), Some(label));
            assert!(node.supports_action(Action::Click));
            assert_eq!(
                published.invoke(id, &english),
                Some(Invocation::Setup(target))
            );
            assert_eq!(published.invoke(id, &russian), None);
            assert_eq!(published.invoke(id, &preparation), None);
        }
    }

    #[test]
    fn setup_start_needs_the_visible_painted_target_and_current_readiness() {
        let ready = Scope::Setup(Box::new(setup::Scope::fixture(None, true)));
        let blocked = Scope::Setup(Box::new(setup::Scope::fixture(None, false)));
        let mut published = Published::default();
        let bounds = Rect::new(2., 4., 36., 48.);
        let start = Target::StartMeeting;
        let samples = || one_sample(start, "Начать встречу", bounds);
        published.update(Some(ready.clone()), samples());
        let id = start.id(published.generation);
        let tree = published.tree();
        let node = &tree
            .nodes
            .iter()
            .find(|(target, _)| *target == id)
            .unwrap()
            .1;
        assert_eq!(node.label(), Some("Начать встречу"));
        assert_eq!(node.bounds(), Some(bounds));
        assert!(node.supports_action(Action::Click));
        assert_eq!(published.invoke(id, &blocked), None);
        assert_eq!(published.invoke(id, &ready), Some(Invocation::Setup(start)));

        published.update(Some(ready.clone()), empty_samples());
        assert_eq!(published.invoke(id, &ready), None);
        published.update(Some(ready.clone()), samples());
        assert_eq!(published.invoke(id, &ready), None);
        assert_eq!(
            published.invoke(start.id(published.generation), &ready),
            Some(Invocation::Setup(start)),
        );
    }

    #[test]
    fn stale_model_cancel_cannot_cancel_a_replacement_download_at_the_same_location() {
        let first = Scope::Setup(Box::new(setup::Scope::fixture(
            Some(Arc::new(AtomicBool::new(false))),
            false,
        )));
        let replacement = Scope::Setup(Box::new(setup::Scope::fixture(
            Some(Arc::new(AtomicBool::new(false))),
            false,
        )));
        let mut published = Published::default();
        let cancel = Target::CancelModel;
        let samples = || one_sample(cancel, "Отменить", Rect::new(1., 1., 5., 6.));
        published.update(Some(first.clone()), samples());
        let id = cancel.id(published.generation);
        assert_eq!(
            published.invoke(id, &first),
            Some(Invocation::Setup(cancel))
        );
        assert_eq!(published.invoke(id, &replacement), None);
        published.update(Some(replacement.clone()), samples());
        assert_eq!(published.invoke(id, &replacement), None);
        assert_eq!(
            published.invoke(cancel.id(published.generation), &replacement),
            Some(Invocation::Setup(cancel))
        );
    }
}
