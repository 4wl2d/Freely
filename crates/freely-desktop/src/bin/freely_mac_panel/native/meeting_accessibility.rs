//! Project GPUI layout samples onto native accessibility nodes. The mapping
//! in targets.rs preserves identifiers, roles, and traversal order. The frame
//! module collects only controls that GPUI actually paints and clips to view.
mod announcements;
mod frame;
mod targets;
#[cfg(test)]
mod tests;

use announcements::{Announcement, Announcements, Urgency};
pub(crate) use frame::Frame;
pub(crate) use targets::Target;
use targets::NODE_COUNT;

use super::Message;
use crate::model::ModelControl;
use crate::preparation::SetupChoice;
use crate::settings_window::SettingsControl;
use crate::view::meeting_context::Action as ContextAction;
use crate::view::welcome;
use crate::view::{
    presentation, screen_context, DiagnosticsOrigin, EndChoice, HeardQuestion, MeetingFix,
    MeetingUiAction,
};
use freely_desktop::answer_actions::AnswerAction;
use freely_desktop::kit::Mark;
use freely_mac_host::protocol::{
    AnswerGenerationId, AnswerRetry, AudioSourceRetry, MeetingAudioAction, MeetingAudioSource,
    MeetingQuickAction, Route, ShellAction,
};
use gpui::{Bounds, Pixels, WindowId};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{define_class, msg_send, DefinedClass, MainThreadOnly};
use objc2_app_kit::{
    NSAccessibility, NSAccessibilityAnnouncementKey,
    NSAccessibilityAnnouncementRequestedNotification, NSAccessibilityButtonRole,
    NSAccessibilityCheckBoxRole, NSAccessibilityGroupRole,
    NSAccessibilityLayoutChangedNotification, NSAccessibilityPostNotification,
    NSAccessibilityPostNotificationWithUserInfo, NSAccessibilityPriorityKey,
    NSAccessibilityPriorityLevel, NSAccessibilityRadioButtonRole, NSAccessibilityRole,
    NSAccessibilityStaticTextRole, NSAccessibilityValueChangedNotification, NSButton, NSView,
    NSWindowOrderingMode,
};
use objc2_foundation::{
    ns_string, MainThreadMarker, NSDictionary, NSNumber, NSPoint, NSRect, NSSize, NSString,
};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use tokio::sync::mpsc::UnboundedSender;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AnswerControl {
    Stop(AnswerGenerationId),
    Retry(AnswerRetry),
    Displayed(AnswerAction, AnswerGenerationId),
}

impl AnswerControl {
    pub(crate) fn message(self) -> Message {
        match self {
            Self::Displayed(action, generation) => Message::DisplayedAnswer(action, generation),
            Self::Stop(generation) => Message::Action(ShellAction::StopAnswer { generation }),
            Self::Retry(AnswerRetry::Text(generation)) => {
                Message::Action(ShellAction::RetryAnswer { generation })
            }
            Self::Retry(AnswerRetry::Screen(generation)) => Message::ScreenContext(
                crate::view::screen_context::Action::OpenForRetry(generation),
            ),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct MeetingAudioControl {
    pub(crate) session: Uuid,
    pub(crate) action: MeetingAudioAction,
    pub(crate) revision: u64,
    pub(crate) power_revision: u64,
    pub(crate) compact: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct MeetingAudioRetryControl {
    pub(crate) session: Uuid,
    pub(crate) source: MeetingAudioSource,
    pub(crate) revision: u64,
}

impl MeetingAudioRetryControl {
    pub(crate) fn request(self) -> AudioSourceRetry {
        AudioSourceRetry {
            session_id: self.session.to_string(),
            source: self.source,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum MeetingPanelControl {
    Hint,
    SelectRoute(Route),
    JumpToLatest,
    /// The next lines of a long answer.
    ReadOn,
    CopySelection(Uuid),
    FocusQuestion,
    SubmitDraft(Option<Uuid>),
    Collapse,
    Expand,
    End,
    UnlockPosition,
    Hide,
    SetCapturePrivacy(bool),
    Actions,
    SharingPrivacy,
    NextAnswerLanguage,
    Audio(MeetingAudioControl),
    RetryAudio(MeetingAudioRetryControl),
    /// Both sides of the call stopped, and one press connects them again.
    RetryAllAudio([MeetingAudioRetryControl; 2]),
    AskScreen,
    ReviewStopCloudAudio,
    RequestUpdatedAnswer(AnswerGenerationId),
    /// Type a question about the answer on screen.
    FollowUp,
    /// The newest words of the call, which open the transcript.
    LiveLine,
    AnswerThis(HeardQuestion),
    OpenFix(MeetingFix),
}

impl MeetingPanelControl {
    pub(crate) fn message(self) -> Message {
        match self {
            Self::Hint => Message::Action(ShellAction::QuickAction {
                action: MeetingQuickAction::Hint,
            }),
            Self::SelectRoute(route) => Message::SelectRoute(route),
            Self::JumpToLatest => Message::JumpToLatest,
            Self::ReadOn => Message::ReadOn,
            Self::CopySelection(id) => Message::CopySelection(Some(id)),
            Self::FocusQuestion => Message::Action(ShellAction::FocusQuestion),
            Self::SubmitDraft(session) => Message::SubmitDraft(session, None),
            Self::Collapse => Message::SetCompactMeeting(true),
            Self::Expand => Message::SetCompactMeeting(false),
            Self::End => Message::ConfirmEnd,
            Self::UnlockPosition => Message::SetPositionLock(false),
            Self::Hide => Message::Action(ShellAction::Hide),
            Self::SetCapturePrivacy(enabled) => Message::SetCapturePrivacy(enabled),
            Self::Actions => Message::Actions(freely_desktop::action_menu::Input::Toggle),
            Self::SharingPrivacy => Message::OpenMeetingPrivacy,
            Self::NextAnswerLanguage => Message::OpenNextMeetingAnswerLanguage,
            Self::Audio(control) => Message::MeetingAudio(control),
            Self::RetryAudio(control) => Message::RetryMeetingAudio(control),
            Self::RetryAllAudio(controls) => Message::RetryAllMeetingAudio(controls),
            Self::AskScreen => Message::ScreenContext(screen_context::Action::Open),
            Self::ReviewStopCloudAudio => Message::MeetingUi(MeetingUiAction::ReviewStopCloudAudio),
            Self::RequestUpdatedAnswer(generation) => {
                Message::MeetingUi(MeetingUiAction::RequestUpdatedAnswer(generation))
            }
            Self::FollowUp => Self::FocusQuestion.message(),
            Self::LiveLine => Message::SelectRoute(Route::Transcript),
            Self::AnswerThis(question) => Message::AnswerThis(question),
            Self::OpenFix(fix) => Message::OpenMeetingFix(fix),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Press {
    ApiImageTest(u64),
    Quick(MeetingQuickAction),
    Answer(AnswerControl),
    Welcome(welcome::Action),
    StartPrepared,
    SpeechConsent(crate::view::cloud_speech_ui::ConsentDecision),
    OpenSettings,
    MeetingPanel(MeetingPanelControl),
    Settings(SettingsControl),
    Diagnostics(DiagnosticsOrigin),
    EndChoice(Uuid, EndChoice),
    ModelControl(ModelControl),
    CloseActions,
}

impl Press {
    fn message(self) -> Message {
        match self {
            Self::ApiImageTest(revision) => {
                Message::ApiAnswer(crate::view::api_answers::Action::VerifyImage(revision))
            }
            Self::Quick(action) => Message::Action(ShellAction::QuickAction { action }),
            Self::Answer(action) => action.message(),
            Self::Welcome(action) => Message::Welcome(action),
            Self::StartPrepared => Message::RequestStartPrepared,
            Self::SpeechConsent(choice) => {
                Message::CloudSpeech(crate::view::cloud_speech_ui::Action::Consent(choice))
            }
            Self::OpenSettings => {
                Message::OpenSettingsSection(crate::settings_window::SettingsSection::Interface)
            }
            Self::MeetingPanel(control) => control.message(),
            Self::Settings(action) => Message::Settings(action),
            Self::Diagnostics(origin) => Message::ChooseDiagnostics(origin),
            Self::EndChoice(revision, choice) => Message::EndChoice(revision, choice),
            Self::ModelControl(control) => Message::ModelControl(control),
            Self::CloseActions => Message::Actions(freely_desktop::action_menu::Input::Dismiss),
        }
    }
}

// Dynamic rows carry the action that was actually painted. In particular a retained
// VoiceOver button must not approve a new preview or a different Presentation.
#[derive(Clone, PartialEq)]
pub(crate) enum Choice {
    MenuRow(Uuid, usize),
    LocalAnswer(crate::view::local_answers::Action),
    ApiAnswer(crate::view::api_answers::Action),
    CustomAnswer(crate::view::custom_answers::Action),
    ChatGpt(crate::view::chatgpt_settings::Action),
    GrokBuild(crate::view::grok_build_settings::Action),
    OfficialPage(crate::official_page::OfficialPage),
    /// Puts the keyboard into the name over a long list of models.
    FindModel,
    CloudSpeech(crate::view::cloud_speech_ui::Action),
    Setup(SetupChoice),
    Settings(SettingsControl),
    Screen(screen_context::Action),
    Presentation(presentation::Action),
    Chrome(crate::view::ChromeAction),
    Meeting(crate::view::MeetingUiAction),
    /// The panel's notes page.
    Context(ContextAction),
    /// The instructions and profiles in a Settings window.
    SettingsContext(WindowId, ContextAction),
}

impl From<SetupChoice> for Choice {
    fn from(value: SetupChoice) -> Self {
        Self::Setup(value)
    }
}

impl From<SettingsControl> for Choice {
    fn from(value: SettingsControl) -> Self {
        Self::Settings(value)
    }
}

impl From<screen_context::Action> for Choice {
    fn from(value: screen_context::Action) -> Self {
        Self::Screen(value)
    }
}

impl From<presentation::Action> for Choice {
    fn from(value: presentation::Action) -> Self {
        Self::Presentation(value)
    }
}

impl From<crate::view::MeetingUiAction> for Choice {
    fn from(value: crate::view::MeetingUiAction) -> Self {
        Self::Meeting(value)
    }
}

impl Choice {
    pub(crate) fn message(self) -> Message {
        match self {
            Self::MenuRow(id, index) => {
                Message::Actions(freely_desktop::action_menu::Input::Click(id, index))
            }
            Self::LocalAnswer(action) => Message::LocalAnswer(action),
            Self::ApiAnswer(action) => Message::ApiAnswer(action),
            Self::CustomAnswer(action) => Message::CustomAnswer(action),
            Self::ChatGpt(action) => Message::ChatGptSettings(action),
            Self::GrokBuild(action) => Message::GrokBuildSettings(action),
            Self::OfficialPage(page) => Message::OpenOfficialPage(page),
            Self::FindModel => Message::FindModel,
            Self::CloudSpeech(action) => Message::CloudSpeech(action),
            Self::Setup(choice) => Message::SetupChoice(choice),
            Self::Settings(control) => Message::Settings(control),
            Self::Screen(action) => Message::ScreenContext(action),
            Self::Presentation(action) => Message::Presentation(action),
            Self::Chrome(action) => Message::Chrome(action),
            Self::Meeting(action) => Message::MeetingUi(action),
            Self::Context(action) => Message::MeetingContext(action),
            Self::SettingsContext(id, action) => Message::SettingsMeetingContext(id, action),
        }
    }
}

/// The mark a choice draws on screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Checked {
    /// One of several exclusive options: a radio row or a segment.
    Radio(bool),
    /// An independent option that is on or off.
    Check(bool),
}

impl Checked {
    fn on(self) -> bool {
        match self {
            Self::Radio(on) | Self::Check(on) => on,
        }
    }
}

/// What a control announces besides its name: the state of the mark it
/// draws, and whether it can act now. VoiceOver reads a radio row as a
/// selected or unselected radio button, a check row as a checked or
/// unchecked check box, and a control that cannot act as dimmed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ControlState {
    checked: Option<Checked>,
    enabled: bool,
    /// The current option of an available group, such as the selected tab
    /// or segment. It reads as enabled, as AppKit's own selected radio
    /// buttons do, although pressing it changes nothing.
    current: bool,
    /// A button that shows or hides more controls reads as expanded or
    /// collapsed (AXExpanded).
    expanded: Option<bool>,
    /// What pressing it does, read after a name that says something else,
    /// such as "Change" for the row "Audio: System default microphone".
    help: Option<&'static str>,
}

impl ControlState {
    const BUTTON: Self = Self {
        checked: None,
        enabled: true,
        current: false,
        expanded: None,
        help: None,
    };

    /// A button that shows or hides more controls in place, such as a
    /// summary row.
    pub(crate) fn disclosure(expanded: bool) -> Self {
        Self {
            expanded: Some(expanded),
            ..Self::BUTTON
        }
    }

    /// A plain push button.
    pub(crate) fn button() -> Self {
        Self::BUTTON
    }

    pub(crate) fn help(self, help: &'static str) -> Self {
        Self {
            help: Some(help),
            ..self
        }
    }

    /// One of several exclusive options, such as a segment.
    pub(crate) fn radio(selected: bool) -> Self {
        Self {
            checked: Some(Checked::Radio(selected)),
            ..Self::BUTTON
        }
    }

    /// An independent setting that is on or off, such as a switch.
    pub(crate) fn check(on: bool) -> Self {
        Self {
            checked: Some(Checked::Check(on)),
            ..Self::BUTTON
        }
    }

    /// One option of a group that is drawn without an action while it is
    /// selected. While the group is `available`, the selected option reads
    /// as selected and enabled instead of dimmed; while the group cannot
    /// change, every option reads as dimmed.
    pub(crate) fn option(selected: bool, available: bool) -> Self {
        Self {
            current: selected && available,
            ..Self::radio(selected).enabled(available)
        }
    }

    /// The state of a kit choice row. A disclosure row reads as a button.
    pub(crate) fn mark(mark: Mark, selected: bool) -> Self {
        match mark {
            Mark::Radio => Self::radio(selected),
            Mark::Check => Self::check(selected),
            Mark::Disclosure => Self::BUTTON,
        }
    }

    /// A disabled control stays readable and reports that it cannot act.
    pub(crate) fn enabled(self, enabled: bool) -> Self {
        Self {
            enabled,
            current: self.current && enabled,
            ..self
        }
    }

    /// The state a painted fixed control reports. Whatever its caller says,
    /// a button painted without an action cannot act; only the current
    /// option of an available group keeps reading as enabled.
    fn painted(self, target: Target, action: Option<&Press>, value: Option<&str>) -> Self {
        self.enabled(self.enabled && (self.current || can_act(target, action, value)))
    }

    /// Whether the published node reads as enabled once its action is known.
    fn published(self, action: Option<&Press>) -> bool {
        self.enabled && (action.is_some() || self.current)
    }
}

/// Whether a painted fixed control can act. A disabled control paints its
/// marker without an action and gives the reason as its value. The quick
/// actions carry their action themselves, so for them the reason alone
/// marks the disabled state.
fn can_act(target: Target, action: Option<&Press>, value: Option<&str>) -> bool {
    action.is_some() || (target.action().is_some() && value.is_none())
}

/// The AppKit role of a node: static text, a button, or a control that
/// reads its mark.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NativeRole {
    StaticText,
    Button,
    RadioButton,
    CheckBox,
}

impl NativeRole {
    fn of(text: bool, checked: Option<Checked>) -> Self {
        match (text, checked) {
            (true, _) => Self::StaticText,
            (false, None) => Self::Button,
            (false, Some(Checked::Radio(_))) => Self::RadioButton,
            (false, Some(Checked::Check(_))) => Self::CheckBox,
        }
    }

    fn appkit(self) -> &'static NSAccessibilityRole {
        unsafe {
            match self {
                Self::StaticText => NSAccessibilityStaticTextRole,
                Self::Button => NSAccessibilityButtonRole,
                Self::RadioButton => NSAccessibilityRadioButtonRole,
                Self::CheckBox => NSAccessibilityCheckBoxRole,
            }
        }
    }
}

/// The action a retained node was painted with and whether it may run now.
#[derive(Default)]
struct Control {
    press: Cell<Option<Press>>,
    enabled: Cell<bool>,
}

struct Action {
    control: Rc<Control>,
    choice: Option<Choice>,
    send: UnboundedSender<Message>,
}

/// Which node of the last frame goes on with a choice: the one in the same
/// place when several controls offer the choice, such as Refresh beside two
/// messages, and otherwise the first that had it.
fn kept<T>(
    previous: &[(Choice, T)],
    choice: &Choice,
    same_place: impl Fn(&T) -> bool,
) -> Option<usize> {
    let position = |here: &dyn Fn(&T) -> bool| {
        previous
            .iter()
            .position(|(known, node)| known == choice && here(node))
    };
    position(&same_place).or_else(|| position(&|_| true))
}

struct Node {
    view: Retained<NSView>,
    control: Option<Rc<Control>>,
}

impl Node {
    fn new(target: Target, mtm: MainThreadMarker, send: &UnboundedSender<Message>) -> Self {
        Self::create(target.identifier(), target.is_text(), None, mtm, send)
    }

    fn create(
        id: &str,
        text: bool,
        choice: Option<Choice>,
        mtm: MainThreadMarker,
        send: &UnboundedSender<Message>,
    ) -> Self {
        let (view, control) = if text {
            (
                NSView::initWithFrame(NSView::alloc(mtm), NSRect::ZERO),
                None,
            )
        } else {
            let control = Rc::new(Control::default());
            let view = ActionView::alloc(mtm).set_ivars(Action {
                control: control.clone(),
                choice,
                send: send.clone(),
            });
            let view: Retained<ActionView> =
                unsafe { msg_send![super(view), initWithFrame: NSRect::ZERO] };
            (view.into_super().into_super().into_super(), Some(control))
        };
        view.setAccessibilityElement(true);
        view.setAccessibilityRole(Some(NativeRole::of(text, None).appkit()));
        view.setAccessibilityIdentifier(Some(&NSString::from_str(id)));
        view.setHidden(true);
        Self { view, control }
    }

    fn press(&self) -> Option<Press> {
        self.control
            .as_ref()
            .and_then(|control| control.press.get())
    }

    fn disable(&self) {
        if let Some(control) = &self.control {
            control.press.set(None);
            control.enabled.set(false);
        }
    }

    /// Applies the role, the AX value, the expanded and enabled state. Returns
    /// whether the value VoiceOver reads changed.
    fn update_state(
        &self,
        text: bool,
        state: ControlState,
        value: Option<&str>,
        help: Option<&str>,
    ) -> bool {
        let view = &self.view;
        // Static text never reads a mark.
        let checked = state.checked.filter(|_| !text);
        let role = NativeRole::of(text, checked);
        if view.accessibilityRole().as_deref() != Some(role.appkit()) {
            view.setAccessibilityRole(Some(role.appkit()));
        }
        if let Some(control) = &self.control {
            control.enabled.set(state.enabled);
        }
        // A disclosure button reads expanded or collapsed; any other
        // control never reads as expanded. A disclosure sets its state on
        // every publish, so a fresh node reads collapsed from the start
        // rather than only after its first expansion.
        let disclosure = state.expanded.filter(|_| !text);
        let expanded = disclosure.unwrap_or(false);
        let expansion_changed = view.isAccessibilityExpanded() != expanded;
        if expansion_changed || disclosure.is_some() {
            view.setAccessibilityExpanded(expanded);
        }
        // A control that reads its mark carries the mark in AXValue, so any
        // other words, such as why it is disabled, move to its help.
        let help = match (checked, help.or(state.help)) {
            (_, Some(help)) => Some(help),
            (Some(_), None) => value,
            (None, None) => None,
        };
        let help = help.map(NSString::from_str);
        if view.accessibilityHelp().as_deref() != help.as_deref() {
            view.setAccessibilityHelp(help.as_deref());
        }
        let previous = view.accessibilityValue();
        match checked {
            Some(checked) => {
                let on = i32::from(checked.on());
                let current = previous
                    .and_then(|value| value.downcast::<NSNumber>().ok())
                    .map(|value| value.as_i32());
                if current == Some(on) {
                    return expansion_changed;
                }
                unsafe { view.setAccessibilityValue(Some(&NSNumber::new_i32(on))) };
            }
            None => {
                let value = value.map(NSString::from_str);
                // A node that read a mark before may still hold a number.
                let unchanged = match (previous, &value) {
                    (None, None) => true,
                    (Some(previous), Some(value)) => previous
                        .downcast::<NSString>()
                        .is_ok_and(|previous| *previous == **value),
                    _ => false,
                };
                if unchanged {
                    return expansion_changed;
                }
                // AXStaticText exposes its text to VoiceOver through AXValue.
                match &value {
                    Some(value) => unsafe { view.setAccessibilityValue(Some(value)) },
                    None => unsafe { view.setAccessibilityValue(None) },
                }
            }
        }
        true
    }
}

/// Asks VoiceOver to read a message once it finishes what it is saying, as
/// a polite live region does for Narrator on Windows, or at once for an
/// error.
fn announce(view: &NSView, announcement: &Announcement) {
    let words = NSString::from_str(&announcement.words);
    let priority = match announcement.urgency {
        Urgency::Polite => NSAccessibilityPriorityLevel::Medium,
        Urgency::Assertive => NSAccessibilityPriorityLevel::High,
    };
    let priority = NSNumber::new_isize(priority.0);
    // SAFETY: AppKit's notification keys are immutable framework constants.
    let keys = unsafe { [NSAccessibilityAnnouncementKey, NSAccessibilityPriorityKey] };
    let info = NSDictionary::<NSString, AnyObject>::from_slices(
        &keys,
        &[words.as_ref(), priority.as_ref()],
    );
    // Announcements belong to a window; the panel's own window speaks them.
    let window = view.window();
    let element: &AnyObject = match &window {
        Some(window) => window.as_ref(),
        None => view.as_ref(),
    };
    // SAFETY: the element is a live AppKit object and the user info maps the
    // documented keys to a string and a number.
    unsafe {
        NSAccessibilityPostNotificationWithUserInfo(
            element,
            NSAccessibilityAnnouncementRequestedNotification,
            Some(&info),
        )
    };
}

fn replace_action_view(previous: Option<Press>, next: Option<Press>) -> bool {
    // A retained element must never begin controlling a different object.
    // Comparing the complete action also covers new generation-bound buttons.
    next.is_some() && previous != next
}

pub(crate) struct Projection {
    nodes: [RefCell<Rc<Node>>; NODE_COUNT],
    choices: RefCell<Vec<(Choice, Node)>>,
    announcements: RefCell<Announcements>,
    send: UnboundedSender<Message>,
}

define_class!(
    #[unsafe(super(NSButton))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Action]
    struct ActionView;

    impl ActionView {
        #[unsafe(method(drawRect:))]
        fn draw(&self, _dirty_rect: NSRect) {
            // GPUI draws the button in this same rectangle.
        }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            false
        }

        // GPUI paints a disabled control without a click handler, so its node
        // reports the same state and refuses a press.
        #[unsafe(method(isAccessibilityEnabled))]
        fn is_accessibility_enabled(&self) -> bool {
            self.ivars().control.enabled.get()
        }

        #[unsafe(method(accessibilityPerformPress))]
        fn perform_press(&self) -> bool {
            let action = self.ivars();
            action.control.enabled.get()
                && !self.isHiddenOrHasHiddenAncestor()
                && self.window().is_some_and(|window| window.isVisible())
                && action
                    .control
                    .press
                    .get()
                    .map(Press::message)
                    .or_else(|| action.choice.clone().map(Choice::message))
                    .is_some_and(|message| action.send.send(message).is_ok())
        }
    }
);

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Projection]
    pub(crate) struct MeetingAccessibility;

    impl MeetingAccessibility {
        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, _point: NSPoint) -> Option<Retained<NSView>> {
            // GPUI and the native editors own pointer input and keyboard focus.
            None
        }
    }
);

impl MeetingAccessibility {
    pub(crate) fn install(
        content: &NSView,
        gpui_view: &NSView,
        mtm: MainThreadMarker,
        send: UnboundedSender<Message>,
    ) -> Retained<Self> {
        let nodes = Target::ALL.map(|target| RefCell::new(Rc::new(Node::new(target, mtm, &send))));
        let group = Self::alloc(mtm).set_ivars(Projection {
            nodes,
            choices: RefCell::default(),
            announcements: RefCell::default(),
            send,
        });
        let group: Retained<Self> =
            unsafe { msg_send![super(group), initWithFrame: content.bounds()] };
        group.setAccessibilityElement(true);
        group.setAccessibilityRole(Some(unsafe { NSAccessibilityGroupRole }));
        group.setAccessibilityLabel(Some(ns_string!("Freely")));
        group.setAutoresizingMask(gpui_view.autoresizingMask());
        for slot in &group.ivars().nodes {
            let node = Rc::clone(&slot.borrow());
            group.addSubview(&node.view);
        }
        content.addSubview_positioned_relativeTo(
            &group,
            NSWindowOrderingMode::Above,
            Some(gpui_view),
        );
        group
    }

    pub(crate) fn clear(&self) {
        self.publish(std::array::from_fn(|_| None), Vec::new());
    }

    fn publish(&self, frame: [Option<Sample>; NODE_COUNT], choices: Vec<ChoiceSample>) {
        // A deferred render may outlive Hide. Never republish into an ordered-out window.
        let visible = self.window().is_some_and(|window| window.isVisible());
        let height = self.bounds().size.height;
        let mut layout_changed = false;
        let projection = self.ivars();
        let announcements = projection.announcements.borrow_mut().next(visible, &frame);
        // Words that are announced now are not also posted as a change.
        let announced = |target: Target| {
            announcements
                .iter()
                .any(|said| said.target == target || target.repeats().contains(&said.target))
        };
        for ((target, slot), sample) in Target::ALL.into_iter().zip(&projection.nodes).zip(frame) {
            let mut node = Rc::clone(&slot.borrow());
            let Some(sample) = sample.filter(|sample| visible && !sample.clipped) else {
                node.disable();
                let view = &node.view;
                if !view.isHidden() {
                    view.setHidden(true);
                    view.setAccessibilityLabel(None);
                    view.setAccessibilityHelp(None);
                    unsafe { view.setAccessibilityValue(None) };
                    layout_changed = true;
                }
                continue;
            };
            let previous = node.press();
            let next = sample.action.or_else(|| target.action().map(Press::Quick));
            if replace_action_view(previous, next) {
                node = Rc::new(Node::new(target, self.mtm(), &projection.send));
                // Retained AX elements can outlive the action they represented.
                let retired = slot.replace(Rc::clone(&node));
                retired.disable();
                self.addSubview_positioned_relativeTo(
                    &node.view,
                    NSWindowOrderingMode::Above,
                    Some(&retired.view),
                );
                retired.view.removeFromSuperview();
                layout_changed = true;
            }
            let view = &node.view;
            if let Some(control) = &node.control {
                control.press.set(next);
            }
            let rect = cocoa_frame(sample.bounds, height);
            if rect != view.frame() {
                view.setFrame(rect);
                layout_changed = true;
            }
            let label = NSString::from_str(&sample.label);
            if view.accessibilityLabel().as_deref() != Some(&*label) {
                view.setAccessibilityLabel(Some(&label));
            }
            let state = ControlState {
                enabled: sample.state.published(next.as_ref()),
                ..sample.state
            };
            let value_changed = node.update_state(
                target.is_text(),
                state,
                sample.value.as_deref(),
                sample.help,
            );
            if value_changed
                && !announced(target)
                && (state.checked.is_some()
                    || state.expanded.is_some()
                    || target.announces_changes())
                && !view.isHidden()
            {
                unsafe {
                    NSAccessibilityPostNotification(view, NSAccessibilityValueChangedNotification)
                };
            }
            if view.isHidden() {
                view.setHidden(false);
                layout_changed = true;
            }
        }
        // The nodes are in place, so a message that is spoken can be found.
        for announcement in &announcements {
            announce(self, announcement);
        }
        // The inventory is variable in size. Keep each visible button bound to
        // its exact choice. A retained AX reference must never select the app
        // or device that later occupies the same row.
        let mut previous = projection.choices.take();
        let mut current = Vec::with_capacity(choices.len());
        for sample in choices.into_iter().filter(|_| visible) {
            let id = NSString::from_str(&sample.id);
            let same_place =
                |node: &Node| node.view.accessibilityIdentifier().as_deref() == Some(&*id);
            let node = if let Some(index) = kept(&previous, &sample.choice, same_place) {
                let node = previous.swap_remove(index).1;
                // The choice moved to another place of the page.
                if !same_place(&node) {
                    node.view.setAccessibilityIdentifier(Some(&id));
                }
                node
            } else {
                let node = Node::create(
                    &sample.id,
                    false,
                    Some(sample.choice.clone()),
                    self.mtm(),
                    &projection.send,
                );
                self.addSubview(&node.view);
                layout_changed = true;
                node
            };
            let rect = cocoa_frame(sample.bounds, height);
            if rect != node.view.frame() {
                node.view.setFrame(rect);
                layout_changed = true;
            }
            let label = NSString::from_str(&sample.label);
            if node.view.accessibilityLabel().as_deref() != Some(&*label) {
                node.view.setAccessibilityLabel(Some(&label));
                layout_changed = true;
            }
            // A choice keeps its node while only its mark or availability
            // changes, so VoiceOver hears the new value in place.
            if node.update_state(false, sample.state, sample.value, None)
                && (sample.state.checked.is_some() || sample.state.expanded.is_some())
                && !node.view.isHidden()
            {
                unsafe {
                    NSAccessibilityPostNotification(
                        &node.view,
                        NSAccessibilityValueChangedNotification,
                    )
                };
            }
            node.view.setHidden(false);
            current.push((sample.choice, node));
        }
        // A choice that appears later in the paint order, such as an Actions
        // row brought back by a shorter search, is moved into place. Nodes
        // already in order keep their place, so VoiceOver focus stays put.
        let last = Rc::clone(&projection.nodes[NODE_COUNT - 1].borrow());
        let address = |view: &NSView| view as *const NSView as usize;
        let mut views: Vec<&NSView> = vec![&last.view];
        views.extend(current.iter().map(|(_, node)| &*node.view));
        let painted: Vec<usize> = views[1..].iter().map(|view| address(view)).collect();
        let children: Vec<usize> = self.subviews().iter().map(|view| address(&view)).collect();
        for (item, after) in placements(&children, address(&last.view), &painted) {
            let find = |wanted: usize| views.iter().copied().find(|view| address(view) == wanted);
            if let (Some(item), Some(after)) = (find(item), find(after)) {
                self.addSubview_positioned_relativeTo(
                    item,
                    NSWindowOrderingMode::Above,
                    Some(after),
                );
                layout_changed = true;
            }
        }
        drop(views);
        projection.choices.replace(current);
        for (_, retired) in previous {
            retired.disable();
            retired.view.setHidden(true);
            retired.view.setAccessibilityLabel(None);
            retired.view.removeFromSuperview();
            layout_changed = true;
        }
        if visible && layout_changed {
            // This event refreshes the tree without moving keyboard or VoiceOver focus.
            unsafe {
                NSAccessibilityPostNotification(self, NSAccessibilityLayoutChangedNotification)
            };
        }
    }
}

/// The moves that put `painted` in order directly after `anchor` among
/// `children`, as `(item, after)` pairs. The longest run of items already
/// in order stays where it is, so as few nodes as possible move.
fn placements<T: PartialEq + Copy>(children: &[T], anchor: T, painted: &[T]) -> Vec<(T, T)> {
    let at = |item: &T| children.iter().position(|child| child == item);
    let positions: Vec<Option<usize>> = painted.iter().map(at).collect();
    // The longest increasing run of present positions, by dynamic
    // programming; the inventory holds at most a few dozen rows.
    let mut length = vec![0usize; painted.len()];
    let mut link = vec![None; painted.len()];
    for i in 0..painted.len() {
        let Some(here) = positions[i] else { continue };
        length[i] = 1;
        for j in 0..i {
            if positions[j].is_some_and(|there| there < here) && length[j] + 1 > length[i] {
                length[i] = length[j] + 1;
                link[i] = Some(j);
            }
        }
    }
    let mut keep = vec![false; painted.len()];
    let mut next = (0..painted.len())
        .filter(|&i| length[i] > 0)
        .max_by_key(|&i| length[i]);
    while let Some(i) = next {
        keep[i] = true;
        next = link[i];
    }
    let mut previous = anchor;
    let mut moves = Vec::new();
    for (i, &item) in painted.iter().enumerate() {
        if positions[i].is_some() && !keep[i] {
            moves.push((item, previous));
        }
        previous = item;
    }
    moves
}

struct Sample {
    bounds: Bounds<Pixels>,
    /// Painted, but scrolled out of view. It has no node until it returns.
    clipped: bool,
    label: String,
    value: Option<String>,
    action: Option<Press>,
    help: Option<&'static str>,
    state: ControlState,
}

struct ChoiceSample {
    bounds: Bounds<Pixels>,
    id: String,
    label: String,
    /// Why the choice waits.
    value: Option<&'static str>,
    choice: Choice,
    state: ControlState,
}

fn cocoa_frame(bounds: Bounds<Pixels>, view_height: f64) -> NSRect {
    let x = f64::from(f32::from(bounds.origin.x));
    let y = f64::from(f32::from(bounds.origin.y));
    let width = f64::from(f32::from(bounds.size.width));
    let height = f64::from(f32::from(bounds.size.height));
    NSRect::new(
        NSPoint::new(x, view_height - y - height),
        NSSize::new(width, height),
    )
}
