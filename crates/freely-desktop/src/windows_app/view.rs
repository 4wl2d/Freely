//! Render and navigate the primary panel and Settings window. Child modules
//! own each screen, while commands return to the same SetupWindow entity.

mod answers;
mod appearance;
mod audio;
mod controls;
mod feedback;
mod landscape;
mod languages;
mod meeting;
mod meeting_answer;
mod onboarding;
pub(super) mod page;
mod privacy;
mod settings;
pub(super) mod setup;
pub(super) mod sheet;
mod speech;
mod style;
mod tools;

use crate::windows_app::accessibility::{
    invoke_setup, Frame as AccessibilityFrame, Target as AccessibilityTarget,
};
use crate::windows_app::settings_window::Section;
use crate::windows_app::{
    chatgpt_settings, context_settings, grok_build_settings, Desktop, LiveMeeting, SetupWindow,
};
use answers::{render_answer_setup, selected_answer};
use appearance::render_hint_shortcut_editor;
use freely_desktop::onboarding::Step;
use freely_desktop::theme::{space, Tone};
use freely_desktop::windows_onboarding::Action as GuideAction;
use freely_storage::InterfaceLanguage;
use gpui::{div, prelude::*, px, rgb, AnyElement, Context, KeyDownEvent, MouseDownEvent, Window};
use meeting::{render_compact_meeting, render_meeting};
use page::{Screen, Tools};
pub(super) use privacy::retry_privacy;
use settings::{display_privacy_notice, render_display_share_confirmation, render_settings_window};
use setup::{
    parts::{Next, Press, Ui},
    render_setup,
};
use speech::{render_speech_consent, render_speech_setup};
pub(super) use style::Style;

impl Render for SetupWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        super::text_scale::apply(window, cx);
        let language = self
            .desktop
            .as_ref()
            .map_or(InterfaceLanguage::English, |d| {
                d.settings.interface_language
            });
        let hidden = self.display_ui_hidden();
        let primary = self.primary_window(window);
        let translucent = if primary {
            self.translucent_backdrop
        } else {
            super::backdrop::supports_translucency(window)
        };
        let opacity = self
            .desktop
            .as_ref()
            .filter(|_| translucent && !hidden)
            .map_or(1., |desktop| desktop.settings.panel_opacity());
        let mut style = Style::new(window, language, opacity, cx);
        style.voices = self
            .desktop
            .as_ref()
            .and_then(|desktop| desktop.meeting.as_ref())
            .is_some_and(|live| live.is_compact() || landscape::fits(window));
        page::draw_with(style.theme);
        if primary {
            self.prepare_actions(window, cx);
        }
        let accessibility = self.accessibility_frame(window, cx);
        if !primary {
            let window_id = window.window_handle().window_id();
            if let Some(settings) = self
                .settings_window
                .as_mut()
                .filter(|settings| settings.handle.window_id() == window_id)
            {
                if std::mem::take(&mut settings.reveal_page) {
                    settings.page_anchor.scroll_to(window, cx);
                    window.request_animation_frame();
                }
            }
            return self
                .settings_for_window(window)
                .map_or_else(div, |settings| {
                    render_settings_window(self, settings, accessibility.as_ref(), style, cx)
                });
        }
        // An answer that stands on the panel has been seen. Elsewhere it marks
        // its tab, and the panel never moves for it. Under Actions it is not.
        let panel_shown = !hidden
            && self.actions.is_none()
            && self.settings_window.is_none()
            && self.hint_shortcut_editor.is_none()
            && !self
                .display_share
                .as_ref()
                .is_some_and(|owner| owner.confirming);
        if let Some(live) = self
            .desktop
            .as_mut()
            .and_then(|desktop| desktop.meeting.as_mut())
            .filter(|live| panel_shown && live.expanded && live.answer_on_screen())
        {
            live.view.unseen_answer = None;
        }
        let action_frame = accessibility.as_ref().filter(|_| self.actions.is_some());
        let accessibility = accessibility.as_ref().filter(|_| self.actions.is_none());
        let live = self
            .desktop
            .as_ref()
            .and_then(|desktop| desktop.meeting.as_ref());
        let compact = live.is_some_and(LiveMeeting::is_compact);

        let confirmation = self.display_share.as_ref().filter(|owner| owner.confirming);
        let covered = self.settings_window.is_some() || confirmation.is_some();
        let mut enter = None;
        let mut scroll = Default::default();
        let page: AnyElement = match (self.desktop.as_ref(), live) {
            _ if hidden => div().into_any_element(),
            (_, Some(_)) if compact && !covered => {
                render_strip(self, accessibility, style, cx).into_any_element()
            }
            (desktop, _) => {
                let mut screen = match (confirmation, desktop) {
                    _ if self.settings_window.is_some() => {
                        render_settings_elsewhere(self, accessibility, style, cx)
                    }
                    (Some(owner), _) => {
                        render_display_share_confirmation(owner, accessibility, style, cx)
                    }
                    (None, Some(desktop)) => {
                        render_desktop(desktop, self, accessibility, style, window, cx)
                    }
                    (None, None) => render_loading(style),
                };
                enter = screen.take_enter();
                scroll = screen.scrolled(&self.page_scroll);
                let tools = self.header_tools(accessibility, style, cx);
                self.with_notices(screen, &tools, accessibility, style, cx)
                    .draw(tools, style)
                    .into_any_element()
            }
        };
        self.on_enter = enter;
        self.turn_to(scroll.0, window, cx);
        self.page_scroll = scroll;

        div()
            .relative()
            .size_full()
            .child(self.render_horizon(compact, hidden, style, window))
            .track_focus(&self.action_focus)
            .capture_any_mouse_down(cx.listener(Self::pointer_down))
            .capture_key_down(cx.listener(Self::actions_key_down))
            .capture_key_up(cx.listener(Self::actions_key_up))
            .on_key_down(cx.listener(Self::panel_navigation))
            .text_color(rgb(style.ink))
            .child(page)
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

/// The meeting in one strip: its controls, then the most important line.
fn render_strip(
    view: &SetupWindow,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> impl IntoElement {
    let controls = view
        .hint_shortcut_editor
        .is_none()
        .then(|| meeting::compact(accessibility, style, cx).mb_1());
    div()
        .id("primary-column")
        .relative()
        .tab_group()
        .size_full()
        .flex()
        .flex_col()
        .child(
            div()
                .id("meeting-bar")
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scroll()
                .px_2()
                .py_1()
                .children(controls)
                .child(render_compact_meeting(accessibility, style, cx)),
        )
}

impl SetupWindow {
    /// The running meeting while its own page is on the panel, and not one of
    /// the pages that open over it.
    pub(super) fn meeting_page(&self) -> Option<&LiveMeeting> {
        let live = self.desktop.as_ref()?.meeting.as_ref()?;
        let covered = live.confirm_end
            || self.hint_shortcut_editor.is_some()
            || (self.context_settings.is_some() && !live.saving);
        (!covered).then_some(live)
    }

    pub(super) fn asks_to_end(&self) -> bool {
        self.desktop
            .as_ref()
            .and_then(|desktop| desktop.meeting.as_ref())
            .is_some_and(|live| live.confirm_end)
    }

    /// Adds what the window itself has to say to a page: privacy that Windows
    /// refused, and what came of hiding the panel. The meeting's page says
    /// both itself, and a page without the window's tools says neither. Nor
    /// does End, which asks one question.
    fn with_notices(
        &self,
        screen: Screen,
        tools: &Tools,
        accessibility: Option<&AccessibilityFrame>,
        style: Style,
        cx: &Context<Self>,
    ) -> Screen {
        if tools.privacy.is_none() || self.asks_to_end() || self.meeting_page().is_some() {
            return screen;
        }
        let hiding = self
            .display_share
            .as_ref()
            .and_then(|owner| owner.notice)
            .map(|notice| page::status(Tone::Accent, display_privacy_notice(style, notice)));
        screen
            .held(style.privacy_failure(self.privacy_status(), accessibility, cx))
            .held(hiding)
    }

    /// The control that had the keyboard can leave with its page. The window
    /// takes over then, or Tab, Enter and Escape would reach nothing.
    pub(super) fn keep_keyboard(window: &mut Window, cx: &mut Context<Self>) {
        cx.on_focus_lost(window, |view, window, _| {
            let focus = view
                .settings_for_window(window)
                .map_or(&view.action_focus, |settings| &settings.focus);
            window.focus(focus);
        })
        .detach();
    }

    /// The control under the pointer gets the keyboard, but Enter stays with
    /// the page.
    fn pointer_down(&mut self, _: &MouseDownEvent, _: &mut Window, _: &mut Context<Self>) {
        self.pointed = true;
    }

    /// What scrolls in this window.
    fn scroll_in(&self, window: &Window) -> &gpui::ScrollHandle {
        if let Some(settings) = self.settings_for_window(window) {
            return &settings.scroll;
        }
        // The answer and the transcript scroll by themselves in their page.
        self.meeting_page()
            .filter(|_| self.page_scroll.0 == meeting::PAGE)
            .map_or(&self.page_scroll.1, LiveMeeting::scroll)
    }

    fn panel_navigation(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // While Settings owns input, the panel keeps Tab so the keyboard can
        // reach Return to Settings, and nothing else.
        let settings_elsewhere = self.primary_window(window) && self.settings_window.is_some();
        if self.actions.is_some()
            || self.display_ui_hidden()
            || self.native_dialog_open()
            || (!settings_elsewhere && !self.settings_accepts_control(window))
        {
            return;
        }
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        if mods.alt || mods.platform {
            return;
        }
        if key == "tab" && !mods.control {
            self.pointed = false;
            if mods.shift {
                window.focus_prev();
            } else {
                window.focus_next();
            }
            self.follow_keyboard(window, cx);
        } else if !settings_elsewhere
            && !mods.shift
            && ((!mods.control && key == "escape")
                || (mods.control && super::keyboard::command_key(key) == "["))
        {
            if !event.is_held {
                self.back_from_panel(window, cx);
            }
        } else if key == "enter" && !mods.modified() {
            // A control that Tab went to runs itself on Enter, and a field
            // knows what Enter means in it. A click leaves Enter to the page.
            let (resting, step) = match self.settings_for_window(window) {
                Some(settings) => (&settings.focus, settings.on_enter.borrow().clone()),
                None => (&self.action_focus, self.on_enter.clone()),
            };
            let free = resting.is_focused(window) || self.pointed;
            let Some(step) = step.filter(|_| free && !event.is_held) else {
                return;
            };
            // Letting go of Enter would press the control that was clicked.
            window.focus(resting);
            step(self, window, cx);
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
        } else if self.speech_setup.is_some() {
            self.back_in_speech_setup(cx);
        } else if self.chatgpt_settings.is_some() {
            self.close_chatgpt_settings(cx);
        } else if self.grok_build_settings.is_some() {
            self.grok_build_step(super::grok_build_settings::Step::Back, cx);
        } else if self.answer_setup.is_some() {
            // Esc goes one step back, as the way back in the water does.
            self.leave_answer_page(cx);
        } else if let Some(context) = &self.context_settings {
            // Esc closes the innermost question first and never discards
            // unsaved instructions without asking.
            if context.confirming_delete() {
                self.profile_action(freely_desktop::profiles::Action::CancelDelete, window, cx);
            } else if context.confirming_discard() {
                self.keep_editing_context(cx);
            } else {
                self.leave_context_settings(cx);
            }
        } else if let Some(meeting) = live {
            if meeting.view.confirm_stop_cloud {
                self.ask_to_stop_cloud_speech(false, cx);
            } else if meeting.screen_blocks() {
                self.close_screen_context(window, cx);
            } else if meeting.presentation.picker.is_some() {
                self.close_presentation_picker(cx);
            } else if meeting.preferences_open {
                self.set_meeting_preferences(false, cx);
            } else if meeting.transcript_selection.is_some() {
                self.jump_to_latest(cx);
            }
            // Esc closes what is open inside the panel and never resizes the
            // window. Collapse is an explicit command.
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
        } else if self.prepare_part.is_some() {
            self.close_part(cx);
        } else {
            self.guide_action(GuideAction::Back, cx);
        }
    }
}

/// The panel while Settings is open in its own window. Settings owns input
/// until it closes; this page says so and brings that window back.
fn render_settings_elsewhere(
    view: &SetupWindow,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Screen {
    let label = style.t("Return to Settings", "Вернуться в настройки");
    let enabled = !view.native_dialog_open();
    let button = page::primary("return-to-settings", label)
        .disabled(!enabled)
        .build(style.theme)
        .when(enabled, |button| {
            // The usual control guard refuses input here because Settings
            // owns it, so this one action checks the panel itself.
            button.on_click(cx.listener(|view, _, window, cx| {
                if view.actions.is_none() && view.primary_window(window) {
                    invoke_setup(AccessibilityTarget::ReturnToSettings, view, window, cx);
                }
            }))
        })
        .when_some(accessibility, |button, frame| {
            button.relative().child(frame.marker(
                AccessibilityTarget::ReturnToSettings,
                label.to_owned(),
                None,
            ))
        });
    let ui = Ui {
        style,
        frame: accessibility,
        cx,
    };
    let body = page::stack().child(ui.sentence(style.t(
        "Close Freely Settings to continue meeting preparation.",
        "Закройте настройки Freely, чтобы продолжить подготовку к встрече.",
    )));
    ui.screen(
        "settings-elsewhere",
        style.t("Freely Settings is open", "Открыты настройки Freely"),
        body,
    )
    .primary(label, button)
    .enter(enabled.then_some(
        |view: &mut SetupWindow, window: &mut Window, cx: &mut Context<SetupWindow>| {
            invoke_setup(AccessibilityTarget::ReturnToSettings, view, window, cx);
        },
    ))
}

/// The panel before the saved settings are read.
fn render_loading(style: Style) -> Screen {
    let body = page::stack().child(page::working_note(
        "loading-settings",
        style.t(
            "Loading your settings. Nothing is heard yet.",
            "Загружаем настройки. Freely пока ничего не слышит.",
        ),
    ));
    let headline = style.t("Prepare a meeting", "Подготовка к встрече");
    Screen::new("meeting-panel", headline, body)
}

fn render_desktop(
    desktop: &Desktop,
    view: &SetupWindow,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    window: &mut Window,
    cx: &Context<SetupWindow>,
) -> Screen {
    let context_settings = view.context_settings.as_ref().filter(|_| {
        desktop.is_idle()
            || desktop
                .meeting
                .as_ref()
                .is_some_and(|live| !live.confirm_end && !live.saving)
    });
    let shortcut_editor = view.hint_shortcut_editor.as_ref().filter(|_| {
        !desktop.stopping
            && desktop
                .meeting
                .as_ref()
                .is_none_or(|live| !live.confirm_end)
    });
    let mut kind = Kind::Other;
    let screen = if let Some(settings) = context_settings {
        context_settings::render(settings, accessibility, style, cx)
    } else if let Some(editor) = shortcut_editor {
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
            Some(live) => render_meeting(live, view, accessibility, style, window, cx),
            None if desktop.stopping => render_ending(accessibility, style, cx),
            None if view.pending_plan_start.is_some() => {
                render_plan_check(desktop, accessibility, style, cx)
            }
            None => {
                let (screen, shown) = render_preparation(desktop, view, accessibility, style, cx);
                let start_failed = desktop.start_failure().is_some();
                if shown == Kind::Prepare || (shown == Kind::Guide(Step::Ready) && start_failed) {
                    // It says what failed in its own headline or list.
                    return screen;
                }
                kind = shown;
                screen
            }
        }
    };
    screen.held(desktop.failure().map(|error| {
        let failure = feedback::describe(error, style.russian());
        // A source list on screen reports its own failure as the window
        // feedback status. The banner is read as text there instead of
        // painting that target twice.
        if sources_report_feedback(kind, desktop.sources.error.is_some()) {
            let label = failure.label();
            return controls::readable(
                accessibility,
                feedback::failure_banner(style, &failure, None),
                label,
            );
        }
        // These pages publish the banner as the window feedback status.
        let feedback_accessibility = accessibility.filter(|_| {
            kind == Kind::PlanEditor
                || desktop.guide().is_some()
                || view.answer_setup.is_some()
                || view.next_answer_language().is_some()
                || desktop
                    .meeting
                    .as_ref()
                    .is_some_and(|live| live.confirm_end && !live.saving)
        });
        feedback::failure_banner(style, &failure, feedback_accessibility)
    }))
}

/// The previous meeting is still closing. The page says so once, and a
/// screen reader also hears why Start waits.
fn render_ending(
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Screen {
    let ui = Ui {
        style,
        frame: accessibility,
        cx,
    };
    let closing = style.t(
        "Freely is closing the audio of the last meeting.",
        "Freely закрывает звук прошлой встречи.",
    );
    let body = page::stack().child(
        page::working_note("ending-meeting", closing)
            .relative()
            .children(ui.announces(AccessibilityTarget::WindowFeedback, closing)),
    );
    let headline = style.t("Ending the meeting…", "Завершаем встречу…");
    let screen = ui.screen("meeting-panel", headline, body);
    let label = style.t("Start meeting", "Начать встречу");
    let start = Next {
        id: "start",
        label,
        press: Press::from(AccessibilityTarget::StartMeeting).held(true),
    };
    let reason = setup::Requirement::PreviousMeeting.copy(style);
    ui.primary_named(screen, start, format!("{label} · {reason}"))
        .keycap()
}

/// The saved AI plan is checked before a meeting that will use it.
fn render_plan_check(
    desktop: &Desktop,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Screen {
    let ui = Ui {
        style,
        frame: accessibility,
        cx,
    };
    let checking = if desktop.settings.grok_build_answer.is_some() {
        style.t(
            "Checking the selected Grok Build model…",
            "Проверяем выбранную модель Grok Build…",
        )
    } else {
        style.t(
            "Checking the selected ChatGPT account and model…",
            "Проверяем выбранный аккаунт ChatGPT и модель…",
        )
    };
    let body = page::stack()
        .gap(px(space::S))
        .child(
            page::working_note("checking-plan", checking)
                .relative()
                .children(ui.announces(AccessibilityTarget::WindowFeedback, checking)),
        )
        .children(selected_answer(desktop, style).map(|answer| ui.sentence(answer)));
    // Where every page has its way back, and away from the place of Start,
    // so that a double click there cannot take the start back.
    let cancel = ui.way_back(
        "cancel-plan-start",
        style.t("Cancel start", "Отменить запуск"),
        AccessibilityTarget::CancelStart,
    );
    ui.screen("meeting-panel", style.t("Starting…", "Запуск…"), body)
        .back(Some(cancel))
}

/// What stands on the panel before a meeting, so a failure is said once and
/// where it belongs.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// The returning person's Prepare page, or one of its parts.
    Prepare,
    /// A first-run guide step.
    Guide(Step),
    /// The ChatGPT plan or Grok Build editor.
    PlanEditor,
    /// Another editor, a question or a meeting.
    Other,
}

/// Whether the page's own source list paints the window feedback status for
/// a source failure. Prepare's Audio page says it by itself.
fn sources_report_feedback(kind: Kind, sources_failed: bool) -> bool {
    sources_failed && kind == Kind::Guide(Step::Audio)
}

fn render_preparation(
    desktop: &Desktop,
    view: &SetupWindow,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> (Screen, Kind) {
    if let Some(settings) = &view.chatgpt_settings {
        let rejected = desktop.answers_rejected();
        let screen = chatgpt_settings::render_marked(settings, rejected, accessibility, style, cx);
        (screen, Kind::PlanEditor)
    } else if let Some(settings) = &view.grok_build_settings {
        let screen =
            grok_build_settings::render_marked(desktop, settings, accessibility, style, cx);
        (screen, Kind::PlanEditor)
    } else if let Some(start) = &view.speech_consent {
        let screen = render_speech_consent(desktop, start, accessibility, style, cx);
        (screen, Kind::Other)
    } else if let Some(editor) = &view.speech_setup {
        let screen = render_speech_setup(desktop, editor, accessibility, style, cx);
        (screen, Kind::Other)
    } else if let Some(editor) = &view.answer_setup {
        let screen = render_answer_setup(desktop, editor, accessibility, style, cx);
        (screen, Kind::Other)
    } else if let Some(guide) = desktop.guide() {
        let screen = onboarding::render(guide, desktop, view, accessibility, style, cx);
        (screen, Kind::Guide(guide.step))
    } else {
        let screen = render_setup(desktop, view, accessibility, style, cx);
        (screen, Kind::Prepare)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_source_failure_is_the_window_feedback_only_where_its_list_is_shown() {
        let audio = Kind::Guide(Step::Audio);
        assert!(sources_report_feedback(audio, true));
        assert!(!sources_report_feedback(audio, false));
        for kind in [
            Kind::Prepare,
            Kind::Guide(Step::Welcome),
            Kind::Guide(Step::Speech),
            Kind::Guide(Step::Answers),
            Kind::Guide(Step::Ready),
            Kind::PlanEditor,
            Kind::Other,
        ] {
            assert!(!sources_report_feedback(kind, true));
        }
    }
}
