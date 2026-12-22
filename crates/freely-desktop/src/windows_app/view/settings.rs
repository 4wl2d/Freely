use super::answers::render_answer_setup;
use super::appearance::{
    recovery_from_start_menu, recovery_shortcuts, render_hint_shortcut_editor,
};
use super::controls;
use super::feedback;
use super::page::{self, Screen};
use super::speech::render_speech_setup;
use super::Style;
use crate::windows_app::accessibility::{
    invoke_setup, Choice, Frame as AccessibilityFrame, Target as AccessibilityTarget,
};
use crate::windows_app::display_share_owner::{DisplayShareOwner, PrivacyNotice};
use crate::windows_app::settings_window::rows::PAGE_MARGIN;
use crate::windows_app::settings_window::{parts, Section, SettingsWindow};
use crate::windows_app::{chatgpt_settings, context_settings, grok_build_settings, SetupWindow};
use freely_desktop::icons::Icon;
use freely_desktop::kit;
use freely_desktop::theme::{space, text, Tone};
use gpui::{div, prelude::*, px, rems, rgb, Context, Div, KeyDownEvent, Window};
use navigation::{column, Navigation, Shape};

mod navigation;
mod pages;

/// What the navigation and the page call a section.
struct Page {
    id: &'static str,
    title: &'static str,
    /// The name under an icon, where the navigation is one row.
    short: &'static str,
    icon: Icon,
}

fn page(section: Section, style: Style) -> Page {
    let (id, title, short, icon) = match section {
        Section::Interface => {
            let title = style.t("General", "Основные");
            ("settings-interface", title, title, Icon::Settings)
        }
        Section::Audio => (
            "settings-audio",
            style.t("Sound and transcription", "Звук и расшифровка"),
            style.t("Sound", "Звук"),
            Icon::Waveform,
        ),
        Section::Answers => {
            let title = style.t("AI answers", "Ответы ИИ");
            ("settings-answers", title, title, Icon::Hint)
        }
        Section::Context => (
            "settings-context",
            style.t("Context and instructions", "Контекст и инструкции"),
            style.t("Context", "Контекст"),
            Icon::Document,
        ),
        Section::Privacy => {
            let title = style.t("Privacy", "Защита");
            ("settings-privacy", title, title, Icon::Shield)
        }
        Section::Diagnostics => {
            let title = style.t("Diagnostics", "Диагностика");
            ("settings-diagnostics", title, title, Icon::Pulse)
        }
        Section::About => (
            "settings-about",
            style.t("About and updates", "О Freely и обновления"),
            style.t("About", "О Freely"),
            Icon::Info,
        ),
    };
    Page {
        id,
        title,
        short,
        icon,
    }
}

pub(super) fn render_settings_window(
    view: &SetupWindow,
    settings: &SettingsWindow,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let Some(desktop) = view.desktop.as_ref() else {
        return div();
    };
    if view.display_ui_hidden() {
        return div();
    }
    let root = div()
        .id("freely-settings")
        .track_focus(&settings.focus)
        .tab_group()
        .size_full();
    if !desktop.is_idle() {
        return frame(style)
            .child(
                root.on_key_down(cx.listener(paused_navigation))
                    .child(scrolls("settings-paused").child(column(paused_page(style, cx)))),
            )
            // Publish an empty tree so UI Automation drops the idle controls.
            .when_some(accessibility, |root, frame| {
                root.child(frame.flush_marker())
            });
    }
    let failure = desktop
        .error
        .as_ref()
        .map(|error| feedback::describe(error, style.russian()));
    let mut editor = render_editor(view, accessibility, style, cx);
    *settings.on_enter.borrow_mut() = editor.as_mut().and_then(Screen::take_enter);
    let body = match editor.map(|editor| editor.in_settings(style)) {
        // An editor has the window to itself and ends with its own buttons.
        // They stay in sight below it where there is room for both.
        Some((editor, buttons)) => {
            let failure = failure.map(|failure| failure_line(&failure, accessibility, style));
            page::adaptive(move |room, _| {
                let list = scrolls("settings-editor");
                match buttons {
                    Some(buttons) if Shape::of(room) != Shape::Within => page::stack()
                        .size_full()
                        .child(page::area(
                            "settings-editor",
                            list.child(page::uncut(column(editor))),
                        ))
                        .child(
                            Footer {
                                row: foot(style).child(column(buttons).children(failure)),
                            }
                            .fade(style),
                        ),
                    // The buttons come into sight together: on two lines the
                    // first one would hide that there is another way on.
                    buttons => page::stack().size_full().child(page::area(
                        "settings-editor",
                        list.child(page::uncut(
                            column(editor)
                                .children(buttons.map(page::whole))
                                .children(failure),
                        )),
                    )),
                }
            })
            .into_any_element()
        }
        None => {
            // The Audio page's own list publishes the failure of its sources.
            let sources = settings.section == Section::Audio && desktop.sources.error.is_some();
            let failure = failure.map(|failure| {
                if sources {
                    let line = feedback::failure_line(style, &failure);
                    parts::readable(line, accessibility, &failure.label())
                } else {
                    failure_line(&failure, accessibility, style)
                }
            });
            let available = view.settings_chrome_visible();
            let navigation = Navigation::new(settings.section, available, accessibility, style, cx);
            let content = render_page(view, settings, accessibility, style, cx);
            let footer = footer(available, failure, accessibility, style, cx);
            let scroll = settings.scroll.clone();
            let stacked = settings.stacked.clone();
            page::adaptive(move |room, window| {
                let shape = Shape::of(room);
                stacked.set(shape == Shape::Within);
                let list = scrolls("settings-page").track_scroll(&scroll);
                let window_body = page::stack().size_full();
                match shape {
                    Shape::Beside => window_body
                        .child(
                            div()
                                .flex()
                                .flex_1()
                                .min_h_0()
                                .child(navigation.beside())
                                .child(
                                    list.pl(px(space::S))
                                        .pt(px(19.))
                                        .child(page::uncut(column(content))),
                                ),
                        )
                        .child(footer.fade(style)),
                    Shape::Over => window_body
                        .child(navigation.over(window))
                        .child(list.pt(px(space::XS)).child(page::uncut(column(content))))
                        .child(footer.fade(style)),
                    Shape::Within => window_body.child(
                        list.p_0().child(page::uncut(
                            page::stack()
                                .child(navigation.over(window))
                                .child(
                                    div()
                                        .px(px(PAGE_MARGIN))
                                        .pt(px(space::XS))
                                        .pb(px(space::XL))
                                        .child(column(content)),
                                )
                                .child(footer.row),
                        )),
                    ),
                }
            })
            .into_any_element()
        }
    };
    frame(style)
        .child(
            root.capture_any_mouse_down(cx.listener(SetupWindow::pointer_down))
                .on_key_down(cx.listener(SetupWindow::panel_navigation))
                .child(body),
        )
        .when_some(accessibility, |root, frame| {
            root.child(frame.flush_marker())
        })
}

fn frame(style: Style) -> Div {
    div()
        .relative()
        .size_full()
        // Settings is an opaque page on both platforms.
        .bg(rgb(style.theme.palette.canvas))
        .text_color(rgb(style.ink))
}

/// The part of the window that scrolls, up to the window's edges.
fn scrolls(id: &'static str) -> gpui::Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_col()
        .flex_1()
        .size_full()
        .min_w_0()
        .min_h_0()
        .px(px(PAGE_MARGIN))
        .pt(px(PAGE_MARGIN))
        .pb(px(space::XXL))
        .overflow_y_scroll()
}

/// The editor or the question that is open instead of a section.
fn render_editor(
    view: &SetupWindow,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Option<Screen> {
    let desktop = view.desktop.as_ref()?;
    Some(
        if let Some(owner) = view.display_share.as_ref().filter(|owner| owner.confirming) {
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
            render_speech_setup(desktop, editor, accessibility, style, cx)
        } else if let Some(editor) = &view.chatgpt_settings {
            chatgpt_settings::render_marked(
                editor,
                desktop.answers_rejected(),
                accessibility,
                style,
                cx,
            )
        } else if let Some(editor) = &view.grok_build_settings {
            grok_build_settings::render_marked(desktop, editor, accessibility, style, cx)
        } else if let Some(editor) = &view.answer_setup {
            render_answer_setup(desktop, editor, accessibility, style, cx)
        } else {
            return None;
        },
    )
}

/// The open section: its title once, then its groups.
fn render_page(
    view: &SetupWindow,
    settings: &SettingsWindow,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let title = page(settings.section, style).title;
    page::stack()
        // The margin comes off the gap: a negative one under the title would
        // leave the page shorter than what is in it.
        .gap(px(PAGE_MARGIN - space::S))
        .child(
            div()
                .id("settings-page-title")
                .anchor_scroll(Some(settings.page_anchor.clone()))
                .relative()
                .flex()
                .flex_col()
                .flex_none()
                .child(kit::title(style.theme, title))
                .when_some(accessibility, |heading, frame| {
                    heading.child(frame.marker(
                        AccessibilityTarget::SettingsPageTitle,
                        title.to_owned(),
                        None,
                    ))
                }),
        )
        .child(pages::render(view, settings, accessibility, style, cx))
}

/// What the window could not do, in the window's own feedback status.
fn failure_line(
    failure: &feedback::Feedback,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
) -> Div {
    feedback::failure_line(style, failure).when_some(accessibility, |line, frame| {
        line.relative().child(frame.marker(
            AccessibilityTarget::WindowFeedback,
            failure.label(),
            None,
        ))
    })
}

/// Done at the right of the window's foot, and what went wrong at its left,
/// where it is in sight wherever the page is scrolled.
struct Footer {
    row: Div,
}

fn footer(
    available: bool,
    failure: Option<Div>,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Footer {
    let label = style.t("Done", "Готово");
    let target = AccessibilityTarget::CloseSettings;
    let done = kit::button("settings-close", label)
        .disabled(!available)
        .build(style.theme)
        .relative();
    let done = if available {
        parts::on_activate(done, cx, move |view, window, cx| {
            invoke_setup(target, view, window, cx)
        })
    } else {
        done
    };
    // It is the last control of the window, on screen and for Narrator.
    let done = done.children(accessibility.map(|frame| {
        let choice = Choice::InPlace(target);
        if available {
            frame
                .choice_marker(label.to_owned(), Some(choice))
                .into_any_element()
        } else {
            frame
                .disabled_choice_marker(label.to_owned(), choice)
                .into_any_element()
        }
    }));
    Footer {
        row: foot(style)
            .flex_wrap()
            .items_center()
            .justify_end()
            .gap(px(space::M))
            .children(failure.map(|line| line.flex_1().min_w(rems(12.))))
            .child(done),
    }
}

/// The foot of the window, which its page scrolls behind.
fn foot(style: Style) -> Div {
    div()
        .relative()
        .flex()
        .flex_none()
        .border_t_1()
        .border_color(style.theme.hairline())
        .px(px(PAGE_MARGIN))
        .py(px(space::M + space::XXS))
}

impl Footer {
    /// Lets a page that goes on under the foot sink into it instead of being
    /// cut by it. The page keeps this much room under its last card.
    fn fade(self, style: Style) -> Div {
        let solid = rgb(style.theme.palette.canvas);
        self.row.when(!style.theme.contrast, |row| {
            row.child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top(px(-space::XL))
                    .h(px(space::XL))
                    .bg(gpui::linear_gradient(
                        180.,
                        gpui::linear_color_stop(gpui::Rgba { a: 0., ..solid }, 0.),
                        gpui::linear_color_stop(solid, 1.),
                    )),
            )
        })
    }
}

/// Keys for the paused window. The panel's back stack acts on the running
/// meeting, so Escape here only closes Settings.
fn paused_navigation(
    view: &mut SetupWindow,
    event: &KeyDownEvent,
    window: &mut Window,
    cx: &mut Context<SetupWindow>,
) {
    if view.actions.is_some() || !view.settings_accepts_control(window) {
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
        if let Some(settings) = view.settings_for_window(window) {
            page::show_focused(&settings.scroll, window, cx);
        }
    } else if !mods.shift
        && ((!mods.control && key == "escape")
            || (mods.control && crate::windows_app::keyboard::command_key(key) == "["))
    {
        if !event.is_held {
            view.close_settings(cx);
        }
    } else {
        return;
    }
    window.prevent_default();
    cx.stop_propagation();
}

/// Settings edits the next meeting. While a meeting runs or stops, explain
/// where its live options are instead of showing an empty window.
fn paused_page(style: Style, cx: &Context<SetupWindow>) -> Div {
    let label = style.t("Close Settings", "Закрыть настройки");
    page::stack()
        .gap(px(space::L))
        .child(kit::title(
            style.theme,
            style.t(
                "Settings are available after the meeting",
                "Настройки доступны после встречи",
            ),
        ))
        .child(kit::help(
            style.theme,
            style.t(
                "Privacy, the hint shortcut and the languages of the next meeting are in the meeting panel. Everything else waits until this meeting ends.",
                "Защита, сочетание для подсказки и языки следующей встречи есть в панели встречи. Остальное подождёт до конца этой встречи.",
            ),
        ))
        .child(div().flex().child(parts::button(
            style,
            cx,
            "settings-paused-close",
            label,
            kit::Role::Primary,
            |view, _, cx| view.close_settings(cx),
        )))
}

/// One sentence for a failed update check, the same in Settings and the
/// panel.
pub(super) fn update_failed(style: Style) -> &'static str {
    style.t(
        "Freely could not check for updates. Check your internet connection and try again.",
        "Freely не удалось проверить обновления. Проверьте подключение к интернету и повторите попытку.",
    )
}

pub(super) fn display_privacy_notice(style: Style, notice: PrivacyNotice) -> &'static str {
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

pub(super) fn render_display_share_confirmation(
    owner: &DisplayShareOwner,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Screen {
    let title = style.t(
        "Hide Freely for full-display sharing?",
        "Скрыть Freely для показа всего экрана?",
    );
    let behaviour = style.t(
        "The panel, Settings and Presentation disappear from your screen, so nobody sees them. If a meeting is running, Freely keeps listening.",
        "Панель, настройки и презентация исчезнут с экрана, и их никто не увидит. Если идёт встреча, Freely продолжит слушать.",
    );
    let screen = owner.ends_automatic_screen.then(|| {
        style.t(
            "Automatic screen context turns off.",
            "Автоматический контекст экрана отключится.",
        )
    });
    let shortcuts = owner.shortcuts_available();
    let menu = if shortcuts {
        style.t(
            "Or in the Start menu: Freely End Display Sharing, then Freely Show.",
            "Или в меню «Пуск»: «Freely End Display Sharing», затем «Freely Show».",
        )
    } else {
        recovery_from_start_menu(style)
    };
    let back = style.t("When you finish sharing", "Когда закончите показ");
    let keys = recovery_shortcuts(style);
    let notice = owner
        .notice
        .map(|notice| display_privacy_notice(style, notice));
    let steps = keys.map(|(keys, action)| format!("{action}: {keys}."));
    let mut label = vec![title, behaviour];
    label.extend(screen);
    if shortcuts {
        label.push(back);
        label.extend(steps.iter().map(String::as_str));
    }
    label.push(menu);
    label.extend(notice);
    let label = label.join(" ");
    let disclosure = accessibility
        .map(|frame| frame.marker(AccessibilityTarget::DisplayPrivacyDisclosure, label, None));
    let body = page::stack()
        .gap(px(space::L))
        .child(
            page::stack()
                .gap(px(space::XS))
                .child(page::sentence(behaviour))
                .children(screen.map(page::sentence)),
        )
        .when(shortcuts, |body| {
            let row = |(keys, action): (&'static str, &'static str)| {
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_x(px(space::XL))
                    .gap_y(px(space::XS))
                    .py(px(space::M))
                    .child(
                        page::row_text(action, None)
                            .text_size(text::body())
                            .flex_basis(rems(10.)),
                    )
                    .child(page::whole(
                        div()
                            .my(px(-page::MARGIN))
                            .py(px(page::MARGIN))
                            .child(kit::keycap(style.theme, keys)),
                    ))
            };
            let [unlock, show] = keys;
            body.child(
                page::stack()
                    .child(page::heading(kit::heading(style.theme, back)))
                    .child(row(unlock))
                    .child(page::hairline_over(1.75))
                    .child(row(show)),
            )
        })
        .child(if shortcuts {
            page::sentence(menu)
        } else {
            page::status(Tone::Warning, menu)
        })
        .children(notice.map(|notice| page::status(Tone::Warning, notice)));
    let hide = style.t("Hide Freely", "Скрыть Freely");
    let button = controls::target_button(
        style,
        cx,
        accessibility,
        AccessibilityTarget::BeginDisplayPrivacy,
        hide,
        page::primary("display-privacy-begin", hide),
        true,
    );
    Screen::new("display-privacy", title, body)
        .named(disclosure)
        .back(Some(parts::target_way_back(
            cx,
            accessibility,
            AccessibilityTarget::CancelDisplayPrivacy,
            "display-privacy-cancel",
            style.t("Cancel", "Отмена"),
        )))
        .primary(hide, button)
}
