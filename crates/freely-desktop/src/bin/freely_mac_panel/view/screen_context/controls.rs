//! What the meeting says about automatic screen context outside its page:
//! that it is on, that it is being turned off, and that Hide ended it.
use super::{Action, AutomaticState};
use crate::appearance::theme;
use crate::view::meeting::messages::note;
use crate::view::{text, AccessibilityFrame, PanelView};
use freely_desktop::icons::Icon;
use freely_desktop::kit::{self, Role, Size};
use freely_desktop::theme::Tone;
use freely_mac_host::protocol::MeetingLanguage;
use gpui::{prelude::*, AnyElement, Context, Div};

/// Automatic screen context is on, and the way to turn it off. While that is
/// on its way it shows progress. It offers another try only after a failure.
pub(in crate::view) fn automatic_note(
    view: &PanelView,
    language: MeetingLanguage,
    frame: Option<&AccessibilityFrame>,
    cx: &Context<PanelView>,
) -> Option<Div> {
    let theme = theme();
    let tr = |english, russian| text(language, english, russian);
    let state = &view.screen_picker;
    if state.is_open() || view.screen_context_route().is_none() {
        return None;
    }
    let turn_off = |label: &'static str, name: &'static str| -> AnyElement {
        let button = kit::button("screen-context", label)
            .role(Role::Secondary)
            .size(Size::Small)
            .build(theme);
        view.bind_choice(
            button,
            "freely-screen-context",
            name,
            Action::Close,
            frame,
            cx,
        )
        .into_any_element()
    };
    let on = tr("Screen context is on", "Контекст экрана включён");
    let (tone, title, body, action) = match state.automatic_state()? {
        AutomaticState::On => (
            Tone::Accent,
            on,
            tr(
                "Your AI gets a fresh picture when a question needs it.",
                "ИИ получает новый кадр, когда он нужен для вопроса.",
            ),
            turn_off(
                tr("Turn off", "Отключить"),
                tr("Turn off screen context", "Отключить контекст экрана"),
            ),
        ),
        AutomaticState::TurningOff => (
            Tone::Accent,
            on,
            tr("Turning it off…", "Отключаем…"),
            kit::spinner(theme, "screen-context-turning-off"),
        ),
        AutomaticState::Failed => (
            Tone::Danger,
            tr(
                "Screen context is still on",
                "Контекст экрана всё ещё включён",
            ),
            tr(
                "Freely couldn't turn it off.",
                "Freely не удалось его отключить.",
            ),
            turn_off(
                tr("Try again", "Повторить"),
                tr(
                    "Try again to turn off screen context",
                    "Повторить отключение контекста экрана",
                ),
            ),
        ),
    };
    Some(note(tone, title, body, Some(action), None::<Div>))
}

/// Shown once after Hide turned automatic screen context off.
pub(in crate::view) fn hidden_note(
    view: &PanelView,
    language: MeetingLanguage,
    frame: Option<&AccessibilityFrame>,
    cx: &Context<PanelView>,
) -> Option<Div> {
    let route = view.screen_context_route()?;
    if view.screen_picker.hidden_notice.as_ref() != Some(route) {
        return None;
    }
    let tr = |english, russian| text(language, english, russian);
    let label = tr("Dismiss", "Закрыть");
    let dismiss = kit::icon_button("screen-dismiss-notice", Icon::Close)
        .size(Size::Small)
        .build(theme())
        .tooltip(kit::tooltip(theme(), label));
    Some(note(
        Tone::Accent,
        tr(
            "Automatic screen context turned off",
            "Автоматический контекст экрана отключён",
        ),
        tr(
            "It ends when Freely is hidden. Turn it on again from Ask about screen.",
            "Он отключается, когда Freely скрыт. Включить его снова можно через «Спросить про экран».",
        ),
        None::<Div>,
        Some(view.bind_choice(
            dismiss,
            "freely-screen-dismiss-notice",
            label,
            Action::DismissNotice,
            frame,
            cx,
        )),
    ))
}
