//! Building blocks shared by the Settings pages and their editors. Every
//! control keeps the panel's input guard: it ignores clicks while the action
//! menu is open or while another Freely window owns input.
use crate::windows_app::accessibility::{Frame, Target};
use crate::windows_app::view::page::{self, way_back, WayBack};
use crate::windows_app::view::Style;
use crate::windows_app::SetupWindow;
use freely_desktop::kit::{self, Role};
use gpui::{prelude::*, Context, Div, ElementId, SharedString, Stateful, Window};

/// Attaches the guarded click handler. GPUI also invokes it on Enter or Space
/// for the focused element.
pub(in crate::windows_app) fn on_activate(
    element: Stateful<Div>,
    cx: &Context<SetupWindow>,
    apply: impl Fn(&mut SetupWindow, &mut Window, &mut Context<SetupWindow>) + 'static,
) -> Stateful<Div> {
    element.on_click(cx.listener(move |this, _, window, cx| {
        if this.actions.is_none() && this.settings_accepts_control(window) {
            apply(this, window, cx);
        }
    }))
}

/// A kit button with the guarded handler. Disabled buttons stay visible and
/// ignore input.
pub(in crate::windows_app) fn button(
    style: Style,
    cx: &Context<SetupWindow>,
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    role: Role,
    apply: impl Fn(&mut SetupWindow, &mut Window, &mut Context<SetupWindow>) + 'static,
) -> Stateful<Div> {
    on_activate(
        kit::button(id, label).role(role).build(style.theme),
        cx,
        apply,
    )
}

/// The same button, invoked through the accessibility target so UI
/// Automation and the pointer share one guarded path.
pub(in crate::windows_app) fn target_button(
    style: Style,
    cx: &Context<SetupWindow>,
    frame: Option<&Frame>,
    target: Target,
    id: impl Into<ElementId>,
    label: &str,
    role: Role,
) -> Stateful<Div> {
    let element = kit::button(id, label.to_owned())
        .role(role)
        .build(style.theme);
    marked(
        on_activate(element, cx, move |view, window, cx| {
            crate::windows_app::accessibility::invoke_setup(target, view, window, cx)
        }),
        frame,
        target,
        label,
    )
}

/// The way back of an editor, pressed through its accessibility target.
pub(in crate::windows_app) fn target_way_back(
    cx: &Context<SetupWindow>,
    frame: Option<&Frame>,
    target: Target,
    id: &'static str,
    label: &'static str,
) -> WayBack {
    way_back(id, label, false, |back| {
        let back = on_activate(back, cx, move |view, window, cx| {
            crate::windows_app::accessibility::invoke_setup(target, view, window, cx)
        });
        marked(back, frame, target, label)
    })
}

/// A button of the page's water with the guarded handler. A disabled one
/// stays in place and ignores input.
pub(in crate::windows_app) fn page_button(
    style: Style,
    cx: &Context<SetupWindow>,
    button: kit::Button,
    enabled: bool,
    apply: impl Fn(&mut SetupWindow, &mut Window, &mut Context<SetupWindow>) + 'static,
) -> Stateful<Div> {
    let button = button.disabled(!enabled).build(style.theme);
    if enabled {
        on_activate(button, cx, apply)
    } else {
        button
    }
}

/// Paints the UI Automation marker over the element's whole hit area.
pub(in crate::windows_app) fn marked<E: ParentElement + Styled>(
    element: E,
    frame: Option<&Frame>,
    target: Target,
    label: &str,
) -> E {
    match frame {
        Some(frame) => element
            .relative()
            .child(frame.marker(target, label.to_owned(), None)),
        None => element,
    }
}

/// A radio row whose marker also reads whether it is the selected choice.
pub(in crate::windows_app) fn marked_radio<E: ParentElement + Styled>(
    element: E,
    frame: Option<&Frame>,
    target: Target,
    label: &str,
    selected: bool,
) -> E {
    match frame {
        Some(frame) => element.relative().child(frame.row_marker(
            target,
            label.to_owned(),
            freely_desktop::kit::Mark::Radio,
            selected,
        )),
        None => element,
    }
}

/// An accessible name that starts with a control's visible words and adds
/// whose control it is: "Disconnect · name". The visible ellipsis of a
/// control that asks first is dropped, because it is not read mid-name.
pub(in crate::windows_app) fn composed_name(label: &str, detail: impl std::fmt::Display) -> String {
    format!("{} · {detail}", label.trim_end_matches('…'))
}

/// A read-only line that UI Automation reads as text.
pub(in crate::windows_app) fn readable(element: Div, frame: Option<&Frame>, label: &str) -> Div {
    match frame {
        Some(frame) => element
            .relative()
            .child(frame.choice_marker(label.to_owned(), None)),
        None => element,
    }
}

/// A titled group of controls inside a page or editor. The controls that are
/// put into it say that they are whole: a page ends before a title that has
/// nothing under it.
pub(in crate::windows_app) fn group(
    style: Style,
    title: impl Into<SharedString>,
    help: Option<&str>,
) -> Div {
    style
        .card()
        .child(page::heading(kit::heading(style.theme, title)))
        .when_some(help, |card, help| {
            card.child(page::whole(kit::help(style.theme, help.to_owned())))
        })
}

/// Sizes a choice in a wrapping row: it starts at `basis` rems, shares the
/// spare width of its line and shrinks to its content when large text or a
/// narrow window leaves less room, instead of overflowing the card.
pub(in crate::windows_app) fn tile<E: Styled>(element: E, basis: f32) -> E {
    element.flex_grow().flex_basis(gpui::rems(basis))
}

/// Human copy for a failure message produced below the view. Known texts get
/// a bilingual title and advice; anything else keeps its words under a
/// generic title so nothing is lost.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::windows_app) struct Failure {
    pub(in crate::windows_app) title: &'static str,
    pub(in crate::windows_app) advice: Option<&'static str>,
    pub(in crate::windows_app) detail: Option<String>,
}

pub(in crate::windows_app) fn failure(raw: &str, russian: bool) -> Failure {
    let pick = |en: &'static str, ru: &'static str| if russian { ru } else { en };
    let known = |title: &'static str, advice: Option<&'static str>| Failure {
        title,
        advice,
        detail: None,
    };
    match raw {
        "Enter a new key before loading models."
        | "Enter a new key for this server."
        | "Enter the API key for this exact custom server."
        | "The custom connection changed. Re-enter its API key." => known(
            pick("Enter a new key", "Введите новый ключ"),
            Some(pick(
                "Paste the key again, then press Check key or Show models.",
                "Вставьте ключ ещё раз и нажмите «Проверить ключ» или «Показать модели».",
            )),
        ),
        "Enter an API key for this provider." => known(
            pick("Enter the API key", "Введите ключ API"),
            Some(pick(
                "This provider needs a key from your account.",
                "Для этого сервиса нужен ключ из вашего аккаунта.",
            )),
        ),
        "The saved connection changed. Reload its model catalogue."
        | "The custom connection changed. Reload its model catalog." => known(
            pick("The connection changed", "Подключение изменилось"),
            Some(pick(
                "Go back one step and choose the model again.",
                "Вернитесь на шаг назад и выберите модель ещё раз.",
            )),
        ),
        "The server changed. Review the address and authentication." => known(
            pick("The server address changed", "Адрес сервера изменился"),
            Some(pick(
                "Check the address and the key, then press Show models.",
                "Проверьте адрес и ключ, затем нажмите «Показать модели».",
            )),
        ),
        "The saved answer connection changed. Reopen these settings and try again."
        | "The saved answer connection changed. Verify the current route."
        | "The saved answer connection could not be confirmed."
        | "The answer connection changed. Reload settings and verify the current choice."
        | "Reload answer settings to confirm the saved custom endpoint."
        | "Reopen answer settings to confirm the saved connection." => known(
            pick(
                "Settings changed in another window",
                "Настройки изменились в другом окне",
            ),
            Some(pick(
                "Go back and open this editor again.",
                "Вернитесь назад и откройте этот раздел снова.",
            )),
        ),
        "Review the current connection before testing images."
        | "Review the saved connection before testing images." => known(
            pick("Test the connection first", "Сначала проверьте подключение"),
            Some(pick(
                "Pictures can be tested after the text test passes.",
                "Изображения можно проверить после успешной проверки текста.",
            )),
        ),
        "The selection could not be saved and its newly staged key could not be removed." => known(
            pick("The connection wasn't saved", "Подключение не сохранено"),
            Some(pick(
                "The new key is still in Windows Credential Manager. Remove it there if you no longer need it.",
                "Новый ключ остался в диспетчере учётных данных Windows. Удалите его там, если он больше не нужен.",
            )),
        ),
        "Review the selected custom connection before disconnecting." => known(
            pick("Open this server again", "Откройте этот сервер ещё раз"),
            Some(pick(
                "Then you can disconnect it.",
                "После этого его можно отключить.",
            )),
        ),
        "Open the selected plan's settings to disconnect the account." => known(
            pick(
                "Disconnect from the plan page",
                "Отключите на странице плана",
            ),
            Some(pick(
                "Open the plan's settings and disconnect the account there.",
                "Откройте настройки плана и отключите аккаунт там.",
            )),
        ),
        "The connection test stopped unexpectedly." => known(
            pick("The test stopped", "Проверка прервалась"),
            Some(pick("Try the test again.", "Повторите проверку.")),
        ),
        "The speech connection changed. Verify the current fields." => known(
            pick("The connection changed", "Подключение изменилось"),
            Some(pick(
                "Check the fields and test again.",
                "Проверьте поля и повторите проверку.",
            )),
        ),
        "Speech connection verification was interrupted." => known(
            pick("The test stopped", "Проверка прервалась"),
            Some(pick("Try the test again.", "Повторите проверку.")),
        ),
        _ => Failure {
            title: pick(
                "Could not complete this step",
                "Не удалось выполнить этот шаг",
            ),
            advice: None,
            detail: (!raw.trim().is_empty()).then(|| raw.to_owned()),
        },
    }
}

/// The same copy as one sentence pair, for places that store a message
/// string. Unknown text is returned unchanged.
pub(in crate::windows_app) fn localized(raw: &str, russian: bool) -> String {
    let failure = failure(raw, russian);
    match (failure.detail, failure.advice) {
        (Some(detail), _) => detail,
        (None, Some(advice)) => format!("{}. {advice}", failure.title),
        (None, None) => failure.title.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_failures_have_both_languages_and_unknown_text_is_kept() {
        let english = failure("The connection test stopped unexpectedly.", false);
        let russian = failure("The connection test stopped unexpectedly.", true);
        assert_eq!(english.title, "The test stopped");
        assert_eq!(russian.title, "Проверка прервалась");
        assert!(english.detail.is_none());
        let unknown = failure("HTTP 502 from proxy", true);
        assert_eq!(unknown.title, "Не удалось выполнить этот шаг");
        assert_eq!(unknown.detail.as_deref(), Some("HTTP 502 from proxy"));
        assert!(failure("  ", false).detail.is_none());
        assert_eq!(
            localized("Speech connection verification was interrupted.", true),
            "Проверка прервалась. Повторите проверку."
        );
        assert_eq!(localized("Raw provider text", true), "Raw provider text");
    }

    #[test]
    fn composed_names_drop_the_visible_ellipsis() {
        assert_eq!(
            composed_name("Disconnect…", "user@example.com"),
            "Disconnect · user@example.com"
        );
        assert_eq!(
            composed_name("Отключить от Freely…", "grok-4"),
            "Отключить от Freely · grok-4"
        );
        assert_eq!(
            composed_name("Sign in again", "ChatGPT account 1"),
            "Sign in again · ChatGPT account 1"
        );
    }
}
