//! Project GPUI layout samples onto native accessibility nodes. The mapping
//! in targets.rs preserves identifiers, roles, and traversal order. The frame
//! module collects only controls that GPUI actually paints and clips to view.
mod frame;
mod targets;
#[cfg(test)]
mod tests;

pub(crate) use frame::Frame;
pub(crate) use targets::Target;
use targets::NODE_COUNT;

use super::Message;
use crate::model::ModelControl;
use crate::preparation::SetupChoice;
use crate::settings_window::SettingsControl;
use crate::view::meeting_context::Action as ContextAction;
use crate::view::welcome;
use crate::view::{presentation, screen_context, DiagnosticsOrigin, EndChoice};
use freely_desktop::answer_actions::AnswerAction;
use freely_mac_host::protocol::{
    AnswerGenerationId, AnswerRetry, AudioSourceRetry, MeetingAudioAction, MeetingAudioSource,
    MeetingQuickAction, Route, ShellAction,
};
use gpui::{Bounds, Pixels, WindowId};
use objc2::rc::Retained;
use objc2::{define_class, msg_send, DefinedClass, MainThreadOnly};
use objc2_app_kit::{
    NSAccessibility, NSAccessibilityButtonRole, NSAccessibilityGroupRole,
    NSAccessibilityLayoutChangedNotification, NSAccessibilityPostNotification,
    NSAccessibilityStaticTextRole, NSAccessibilityValueChangedNotification, NSButton, NSView,
    NSWindowOrderingMode,
};
use objc2_foundation::{ns_string, MainThreadMarker, NSPoint, NSRect, NSSize, NSString};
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
    CopySelection(Uuid),
    FocusQuestion,
    SubmitDraft(Option<Uuid>),
    EnableShortcuts,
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
}

impl MeetingPanelControl {
    pub(crate) fn message(self) -> Message {
        match self {
            Self::Hint => Message::Action(ShellAction::QuickAction {
                action: MeetingQuickAction::Hint,
            }),
            Self::SelectRoute(route) => Message::SelectRoute(route),
            Self::JumpToLatest => Message::JumpToLatest,
            Self::CopySelection(id) => Message::CopySelection(Some(id)),
            Self::FocusQuestion => Message::Action(ShellAction::FocusQuestion),
            Self::SubmitDraft(session) => Message::SubmitDraft(session, None),
            Self::EnableShortcuts => Message::Action(ShellAction::EnableShortcuts),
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
    Context(WindowId, ContextAction),
    Diagnostics(DiagnosticsOrigin),
    EndChoice(Uuid, EndChoice),
    ModelControl(ModelControl),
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
            Self::Context(id, action) => Message::SettingsMeetingContext(id, action),
            Self::Diagnostics(origin) => Message::ChooseDiagnostics(origin),
            Self::EndChoice(revision, choice) => Message::EndChoice(revision, choice),
            Self::ModelControl(control) => Message::ModelControl(control),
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
    Setup(SetupChoice),
    Screen(screen_context::Action),
    Presentation(presentation::Action),
}

impl From<SetupChoice> for Choice {
    fn from(value: SetupChoice) -> Self {
        Self::Setup(value)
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
            Self::Setup(choice) => Message::SetupChoice(choice),
            Self::Screen(action) => Message::ScreenContext(action),
            Self::Presentation(action) => Message::Presentation(action),
        }
    }
}

struct Action {
    press: Rc<Cell<Option<Press>>>,
    choice: Option<Choice>,
    send: UnboundedSender<Message>,
}

struct Node {
    view: Retained<NSView>,
    press: Option<Rc<Cell<Option<Press>>>>,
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
        let (view, role, press) = if text {
            (
                NSView::initWithFrame(NSView::alloc(mtm), NSRect::ZERO),
                unsafe { NSAccessibilityStaticTextRole },
                None,
            )
        } else {
            let press = Rc::new(Cell::new(None));
            let view = ActionView::alloc(mtm).set_ivars(Action {
                press: press.clone(),
                choice,
                send: send.clone(),
            });
            let view: Retained<ActionView> =
                unsafe { msg_send![super(view), initWithFrame: NSRect::ZERO] };
            (
                view.into_super().into_super().into_super(),
                unsafe { NSAccessibilityButtonRole },
                Some(press),
            )
        };
        view.setAccessibilityElement(true);
        view.setAccessibilityRole(Some(role));
        view.setAccessibilityIdentifier(Some(&NSString::from_str(id)));
        view.setHidden(true);
        Self { view, press }
    }

    fn disable(&self) {
        if let Some(press) = &self.press {
            press.set(None);
        }
    }
}

fn replace_action_view(previous: Option<Press>, next: Option<Press>) -> bool {
    // A retained element must never begin controlling a different object.
    // Comparing the complete action also covers new generation-bound buttons.
    next.is_some() && previous != next
}

pub(crate) struct Projection {
    nodes: [RefCell<Rc<Node>>; NODE_COUNT],
    choices: RefCell<Vec<(Choice, Node)>>,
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

        #[unsafe(method(accessibilityPerformPress))]
        fn perform_press(&self) -> bool {
            let action = self.ivars();
            !self.isHiddenOrHasHiddenAncestor()
                && self.window().is_some_and(|window| window.isVisible())
                && action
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
        for ((target, slot), sample) in Target::ALL.into_iter().zip(&projection.nodes).zip(frame) {
            let mut node = Rc::clone(&slot.borrow());
            let Some(sample) = sample.filter(|_| visible) else {
                node.disable();
                let view = &node.view;
                if !view.isHidden() {
                    view.setHidden(true);
                    view.setAccessibilityLabel(None);
                    view.setAccessibilityHelp(None);
                    // The view never owns any other value type.
                    unsafe { view.setAccessibilityValue(None) };
                    layout_changed = true;
                }
                continue;
            };
            let previous = node.press.as_ref().and_then(|press| press.get());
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
            if let Some(press) = &node.press {
                press.set(next);
            }
            let rect = cocoa_frame(sample.bounds, height);
            if rect != view.frame() {
                view.setFrame(rect);
                layout_changed = true;
            }
            let label = NSString::from_str(&sample.label);
            if view.accessibilityLabel().as_deref() != Some(&*label) {
                view.setAccessibilityLabel(Some(&label));
                view.setAccessibilityHelp(sample.help.map(NSString::from_str).as_deref());
            }
            if let Some(value) = sample.value {
                let value = NSString::from_str(&value);
                let previous = view
                    .accessibilityValue()
                    .and_then(|value| value.downcast::<NSString>().ok());
                if previous.as_deref() != Some(&*value) {
                    // AXStaticText exposes its text to VoiceOver through AXValue.
                    unsafe { view.setAccessibilityValue(Some(&value)) };
                    if matches!(
                        target,
                        Target::Status
                            | Target::WelcomeTitle
                            | Target::WelcomeData
                            | Target::PreparationStatus
                            | Target::ContextStatus
                            | Target::AnswerOptionsStatus
                            | Target::ScreenNotice
                            | Target::PresentationState
                            | Target::PresentationNotice
                            | Target::AnswerStatus
                            | Target::ApiImageStatus
                            | Target::ApiProbeStatus
                            | Target::LocalAnswerStatus
                            | Target::CustomAnswerStatus
                            | Target::MeetingError
                            | Target::ActionSelection
                            | Target::EndStatus
                            | Target::LocalSpeechModelStatus
                            | Target::SettingsAnswerLanguageStatus
                            | Target::SettingsSpeechLanguageStatus
                    ) && !view.isHidden()
                    {
                        unsafe {
                            NSAccessibilityPostNotification(
                                view,
                                NSAccessibilityValueChangedNotification,
                            )
                        };
                    }
                }
            }
            if view.isHidden() {
                view.setHidden(false);
                layout_changed = true;
            }
        }
        // The inventory is variable in size. Keep each visible button bound to
        // its exact choice. A retained AX reference must never select the app
        // or device that later occupies the same row.
        let mut previous = projection.choices.take();
        let mut current = Vec::with_capacity(choices.len());
        for sample in choices.into_iter().filter(|_| visible) {
            let node = if let Some(index) = previous
                .iter()
                .position(|(choice, _)| *choice == sample.choice)
            {
                previous.swap_remove(index).1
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
            node.view.setHidden(false);
            current.push((sample.choice, node));
        }
        projection.choices.replace(current);
        for (_, retired) in previous {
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

struct Sample {
    bounds: Bounds<Pixels>,
    label: String,
    value: Option<String>,
    action: Option<Press>,
    help: Option<&'static str>,
}

struct ChoiceSample {
    bounds: Bounds<Pixels>,
    id: String,
    label: String,
    choice: Choice,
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
