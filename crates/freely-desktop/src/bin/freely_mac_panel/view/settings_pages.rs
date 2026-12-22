//! Layout for the shared Settings window. The matching navigation and action
//! guards live in settings.rs and are rechecked by runtime/settings.rs.
//!
//! The section tabs sit in one fixed-height row that never wraps. A page is
//! its title once, then groups: a small heading over one card whose rows are
//! separated by hairlines. A row has its label and at most a line of help at
//! the left and its control at the right. Every page ends with the same
//! footer: Done, and above or beside it the question about an open editor,
//! a pending save or a running report, so nothing above the native
//! instructions field moves.
use super::{
    answer_models_settings, hint_shortcut, meeting_context, panel_surface, whisper_language,
    DiagnosticsOrigin, PanelView, SettingsSurface, UpdateNotice,
};
use crate::appearance::theme;
use crate::native::meeting_accessibility::{
    ControlState, Frame as AccessibilityFrame, MeetingPanelControl, Target,
};
use crate::preparation::{self, Preparation};
use crate::settings_window::{
    settings_sections, GuardChoice, PendingLeave, SettingsControl, SettingsScope, SettingsSection,
    SharingPreparation,
};
use crate::view::text;
use crate::Message;
use freely_desktop::icons::{icon_sized, Icon};
use freely_desktop::kit::{self, Role, States};
use freely_desktop::page::{self as pages, joined};
use freely_desktop::theme::{radius, space, text as type_size, Theme, Tone};
use freely_desktop::updates::UpdateStatus;
use freely_mac_host::protocol::{
    MeetingLanguage, DISPLAY_SHARE_SHOW_SHORTCUT, DISPLAY_SHARE_UNLOCK_SHORTCUT,
};
use freely_storage::DesktopLocalSpeechModel;
use gpui::{
    div, prelude::*, px, rems, rgb, AnyElement, App, Bounds, Context, Div, ElementId, FontWeight,
    KeyDownEvent, Pixels, SharedString, Stateful, Window, WindowId,
};

/// Text sizes at or above this show icon-only tabs with the name in a
/// tooltip and VoiceOver, so the row keeps one line at the minimum width.
const ICON_TABS_FROM_PERCENT: u8 = 150;
/// Russian names run longer, so their tabs turn icon-only one step earlier.
const ICON_TABS_FROM_PERCENT_RUSSIAN: u8 = 125;

/// The section tabs' measures, in rems unless named in points. They are
/// shared by the row and the test that all seven fit at 200% text.
const TAB_ICON: f32 = 1.125;
/// An icon-only tab is the icon and its padding, slightly widened to make
/// an easy target.
const ICON_TAB_MIN_WIDTH: f32 = 1.75;
/// A tab with its name under the icon.
const NAMED_TAB_MIN_WIDTH: f32 = 3.5;
/// Points on each side of a tab's content.
const TAB_PADDING: f32 = space::S;
/// Points between tabs.
const TAB_GAP: f32 = space::XXS;
/// Points around the row, room for the focus ring.
const TAB_ROW_PADDING: f32 = 3.;

/// Points between the window's edge and the page.
const PAGE_MARGIN: f32 = space::XL + space::XS;
/// The same for the tabs, whose row has its own padding, so that the first
/// tab stands over the title and the cards.
const TABS_MARGIN: f32 = PAGE_MARGIN - TAB_ROW_PADDING;
/// Points between a card's edge and the words of its rows.
pub(super) const ROW_MARGIN: f32 = space::L + space::XXS;
/// Points between a card's edge and the fill of a row that can be pressed.
/// With it the fill's corners run parallel to the card's.
pub(super) const ROW_INSET: f32 = radius::CARD - radius::CONTROL;

/// Whether the section tabs show only their icons at this text size.
fn icon_tabs(percent: u8, language: MeetingLanguage) -> bool {
    percent
        >= match language {
            MeetingLanguage::English => ICON_TABS_FROM_PERCENT,
            MeetingLanguage::Russian => ICON_TABS_FROM_PERCENT_RUSSIAN,
        }
}

/// A Settings button drawn by the kit. A missing action keeps the button in
/// place, disabled, with its accessibility node doing nothing.
#[allow(clippy::too_many_arguments)]
pub(super) fn settings_button(
    id: &'static str,
    label: &'static str,
    role: Role,
    glyph: Option<Icon>,
    action: Option<SettingsControl>,
    target: Target,
    accessibility: Option<&AccessibilityFrame>,
    cx: &Context<PanelView>,
) -> Stateful<Div> {
    let mut button = kit::button(id, label).role(role).disabled(action.is_none());
    if let Some(glyph) = glyph {
        button = button.icon(glyph);
    }
    button
        .build(theme())
        .relative()
        // A name longer than its card takes a second line.
        .max_w_full()
        .when_some(accessibility, |button, frame| {
            button.child(frame.settings_marker(target, label, action))
        })
        .when_some(action, |button, action| {
            button.on_click(cx.listener(move |view, _, _, _| {
                let _ = view.send.send(Message::Settings(action));
            }))
        })
}

/// The footer's Done, drawn as a Settings button. VoiceOver reads it as a
/// choice painted last, so it follows the page's own choices and is the
/// last control of every section. Without an action it stays in place,
/// disabled, and its node refuses a press.
fn done_button(
    label: &'static str,
    window: WindowId,
    action: Option<SettingsControl>,
    accessibility: Option<&AccessibilityFrame>,
    cx: &Context<PanelView>,
) -> Stateful<Div> {
    kit::button("settings-done", label)
        .role(Role::Secondary)
        .disabled(action.is_none())
        .build(theme())
        .relative()
        .when_some(accessibility, |button, frame| {
            button.child(frame.settings_done_marker(label.into(), window, action.is_some()))
        })
        .when_some(action, |button, action| {
            button.on_click(cx.listener(move |view, _, _, _| {
                let _ = view.send.send(Message::Settings(action));
            }))
        })
}

/// One option of a segmented control. Without an action it stays visible but
/// ignores clicks and leaves the Tab order.
pub(super) fn settings_segment(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
    action: Option<SettingsControl>,
    cx: &Context<PanelView>,
) -> Stateful<Div> {
    // The current value stays in the Tab order; pressing it does nothing.
    let disabled = action.is_none() && !selected;
    let segment = kit::segment_state(theme(), id, label, selected, disabled).relative();
    match action {
        Some(action) => segment.on_click(cx.listener(move |view, _, _, _| {
            let _ = view.send.send(Message::Settings(action));
        })),
        None => segment.cursor_default(),
    }
}

/// A control stacked under words in a row. It hugs its content instead of
/// spanning the card, and takes the card's width when it wraps at large
/// text or in a narrow window.
pub(super) fn hugging(mut control: Div) -> Div {
    control.style().align_self = Some(gpui::AlignSelf::FlexStart);
    control
}

/// The label and help of a row at the left, its control at the right.
/// Narrow windows and large text put the control under the label.
pub(super) fn form_row(
    theme: Theme,
    title: impl Into<SharedString>,
    detail: Option<SharedString>,
    control: impl IntoElement,
) -> Div {
    labelled(kit::row_text(theme, title, detail), control)
}

/// A form row whose label is already built, such as one that carries the
/// setting's status for VoiceOver.
pub(super) fn labelled(label: Div, control: impl IntoElement) -> Div {
    labelled_from(10., label, control)
}

/// A form row whose label needs at least `width` rems beside the control,
/// such as one with a paragraph; with less room the control goes under it.
/// Alone it is no wider than the card.
pub(super) fn labelled_from(width: f32, label: Div, control: impl IntoElement) -> Div {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_x(px(space::XL))
        .gap_y(px(space::M))
        .child(
            div()
                .flex_auto()
                .flex_basis(rems(width))
                .min_w_0()
                .child(pages::whole(label)),
        )
        .child(div().flex_none().max_w_full().child(pages::whole(control)))
}

/// One row of a group. What it stacks, such as a label with its control and
/// the note that explains a problem with it, belongs together.
pub(super) fn row() -> Div {
    div()
        .relative()
        .flex()
        .flex_col()
        .flex_none()
        .justify_center()
        .gap(px(space::M))
        .min_h(rems(2.75))
        .text_size(type_size::body())
        .px(px(ROW_MARGIN))
        .py(px(space::M + space::XXS))
}

/// A row with one control and nothing under it.
pub(super) fn setting(
    theme: Theme,
    title: impl Into<SharedString>,
    detail: Option<SharedString>,
    control: impl IntoElement,
) -> Div {
    row().child(form_row(theme, title, detail, control))
}

/// A row that is one switch: pressing anywhere on it changes the setting.
/// Without `available` it keeps its state, dims the switch and leaves the
/// Tab order; its help or the group says why.
pub(super) fn switch_row(
    theme: Theme,
    id: &'static str,
    title: impl Into<SharedString>,
    detail: Option<SharedString>,
    on: bool,
    available: bool,
) -> Stateful<Div> {
    let p = theme.palette;
    let hover = theme.row_hover_fill();
    let focus = kit::focus_look(theme, None, p.control_hover, p.ink);
    let row = div()
        .id(id)
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(space::XL))
        .m(px(ROW_INSET))
        .min_h(rems(2.25))
        .text_size(type_size::body())
        .px(px(ROW_MARGIN - ROW_INSET))
        .py(px(space::S))
        .rounded(px(radius::CONTROL))
        .child(kit::row_text(theme, title, detail))
        .child(if available {
            kit::switch_track(theme, on)
        } else {
            kit::switch_track_off(theme, on)
        });
    if !available {
        return row.cursor_default().tab_stop(false);
    }
    row.tab_index(0)
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .focused(&focus)
}

/// A note about the switch above it, inside the same row.
pub(super) fn switch_note(note: impl IntoElement) -> Div {
    div()
        .flex_none()
        .px(px(ROW_MARGIN))
        .pb(px(space::M + space::XXS))
        .child(pages::whole(note))
}

/// What a switch sends or costs. The mark says it matters; the words stay
/// calm enough to read as a paragraph.
pub(super) fn caution(theme: Theme, tone: Tone, copy: impl Into<SharedString>) -> Div {
    div()
        .flex()
        .items_start()
        .gap(px(space::M))
        .child(
            icon_sized(
                if tone == Tone::Warning {
                    Icon::Warning
                } else {
                    Icon::Info
                },
                rems(0.875),
            )
            .mt(rems(0.1875))
            .text_color(rgb(if tone == Tone::Neutral {
                theme.palette.muted
            } else {
                theme.palette.tone(tone)
            })),
        )
        .child(kit::help(theme, copy).flex_1().min_w_0())
}

/// A small heading over one card whose rows are separated by hairlines.
pub(super) struct Group {
    heading: Option<SharedString>,
    note: Option<Div>,
    rows: Vec<Row>,
}

struct Row {
    row: AnyElement,
    /// Its own rows say where the page may end.
    list: bool,
}

pub(super) fn group(heading: impl Into<SharedString>) -> Group {
    Group {
        heading: Some(heading.into()),
        note: None,
        rows: Vec::new(),
    }
}

impl Group {
    /// A group that the page title already names.
    pub(super) fn untitled() -> Self {
        Self {
            heading: None,
            note: None,
            rows: Vec::new(),
        }
    }

    /// One line under the heading that holds for every row.
    pub(super) fn note(mut self, note: Div) -> Self {
        self.note = Some(note);
        self
    }

    pub(super) fn row(mut self, row: impl IntoElement) -> Self {
        self.rows.push(Row {
            row: pages::block(row).into_any_element(),
            list: false,
        });
        self
    }

    /// A row that holds a list, whose own rows say where the page may end.
    pub(super) fn list(mut self, list: impl IntoElement) -> Self {
        self.rows.push(Row {
            row: list.into_any_element(),
            list: true,
        });
        self
    }

    pub(super) fn row_when(self, row: Option<impl IntoElement>) -> Self {
        match row {
            Some(row) => self.row(row),
            None => self,
        }
    }

    pub(super) fn build(self, theme: Theme) -> Div {
        // Without a row under it the top edge of the card is a heading alone.
        let edge = pages::MARGIN + 1.;
        let lists = self.rows.iter().map(|row| row.list).collect();
        let name = self.heading.clone().unwrap_or("settings-group".into());
        let mut card = kit::pane(theme)
            .relative()
            .flex()
            .flex_col()
            .flex_none()
            .on_children_prepainted(show_grown(name.into(), lists))
            .child(
                div()
                    .absolute()
                    .top(px(-edge))
                    .child(pages::heading(div().h(px(edge)))),
            );
        for (index, row) in self.rows.into_iter().enumerate() {
            if index > 0 {
                card = card.child(
                    div()
                        .flex_none()
                        .mx(px(ROW_MARGIN))
                        .child(kit::divider(theme)),
                );
            }
            card = card.child(row.row);
        }
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(space::M))
            .when(self.heading.is_some() || self.note.is_some(), |group| {
                group.child(
                    div()
                        .flex()
                        .flex_col()
                        .children(
                            self.heading
                                .map(|name| pages::heading(kit::heading(theme, name))),
                        )
                        .children(self.note.map(pages::whole)),
                )
            })
            .child(card)
    }
}

/// Keeps a row in sight that a press has made taller, with a question, an
/// error or the rows it unfolds. The edge would leave out what no longer fits,
/// and the pressed row would seem to vanish. `lists` says which of the card's
/// rows bring rows of their own.
fn show_grown(
    card: ElementId,
    lists: Vec<bool>,
) -> impl Fn(Vec<Bounds<Pixels>>, &mut Window, &mut App) {
    move |parts, window, _| {
        // The edge of the card comes first, and a hairline after every row.
        let rows: Vec<_> = parts.into_iter().skip(1).step_by(2).collect();
        // Another text size changes every row, and is no press on one.
        let now = (window.rem_size(), rows.clone());
        let before = window.with_global_id(card.clone(), |id, window| {
            window.with_element_state(id, |before: Option<(Pixels, Vec<_>)>, _| (before, now))
        });
        let view = window.content_mask().bounds;
        let grown = before
            .filter(|(size, _)| *size == window.rem_size())
            .and_then(|(_, before)| grown(&before, &rows, view));
        if let Some((_, part)) = grown.filter(|(at, _)| !lists[*at]) {
            pages::show_here(vec![part], window);
        }
    }
}

/// The only row in `view` that is taller than it was, and what of it to show:
/// all of it, with the rows that came under it. Where that has no room, a line
/// that was added at its end counts more than its beginning, and a question in
/// its place less.
fn grown(
    before: &[Bounds<Pixels>],
    now: &[Bounds<Pixels>],
    view: Bounds<Pixels>,
) -> Option<(usize, Bounds<Pixels>)> {
    let unfolded = now.len().checked_sub(before.len())?;
    // Edges stand on whole pixels, so a row that only moved can be up to a
    // pixel taller. A new line is much more.
    let mut taller = before
        .iter()
        .zip(now)
        .enumerate()
        .filter(|(_, (was, row))| row.size.height - was.size.height > px(2.));
    let (at, (was, row)) = taller.next()?;
    // A narrower window changes every row.
    let alone = unfolded > 0 || taller.next().is_none();
    let seen = was.top() < view.bottom() && was.bottom() > view.top();
    if !alone || !seen || was.size.width != row.size.width {
        return None;
    }
    let mut part = now[at..=at + unfolded]
        .iter()
        .fold(*row, |part, row| part.union(row));
    let added = row.size.height - was.size.height;
    if part.size.height > view.size.height && unfolded == 0 && added < was.size.height {
        part.origin.y += was.size.height;
        part.size.height = added;
    }
    Some((at, part))
}

impl PanelView {
    pub(super) fn render_settings(&self, settings: &SettingsSurface, cx: &Context<Self>) -> Div {
        let frame = settings.accessibility.clone().map(AccessibilityFrame::new);
        let id = settings.id;
        let layout = self.settings_layout(settings, frame.as_ref(), cx);
        let body = match settings.section {
            SettingsSection::Interface => {
                hint_shortcut::render(self, id, self.hint_shortcut.state, frame.as_ref(), cx)
            }
            SettingsSection::SoundAndSpeech => self.render_settings_speech(id, frame.as_ref(), cx),
            SettingsSection::ContextAndInstructions => {
                self.context_page(settings, frame.as_ref(), cx)
            }
            SettingsSection::AnswerModels
                if matches!(settings.scope, SettingsScope::MeetingAnswerLanguage) =>
            {
                self.next_languages_page(id, frame.as_ref(), cx)
            }
            SettingsSection::AnswerModels => {
                answer_models_settings::render(self, id, frame.as_ref(), cx)
            }
            SettingsSection::Privacy => self.privacy_page(settings, frame.as_ref(), cx),
            SettingsSection::Diagnostics => self.diagnostics_page(id, frame.as_ref(), cx),
            SettingsSection::About => self.about_page(id, frame.as_ref(), cx),
        };
        // Tab brings every control of the page into sight. The editors move
        // their page as well.
        let id = settings.section.element_id();
        let list = div()
            .id(id)
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .px(px(PAGE_MARGIN))
            .pt(px(space::XS))
            .pb(px(space::XXL))
            .child(pages::uncut(body));
        let body = match settings.section {
            SettingsSection::ContextAndInstructions => {
                pages::area(id, list).track_scroll(&settings.context_scroll)
            }
            _ => pages::area(id, list),
        };
        layout
            .child(body)
            .child(self.settings_footer(settings, frame.as_ref(), cx))
    }

    /// The one page of the window a meeting opens to choose the languages
    /// of the next one.
    fn next_languages_page(
        &self,
        id: WindowId,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let theme = theme();
        let language = self.settings_language();
        page_titled(
            "settings-next-meeting-languages",
            text(
                language,
                "Next meeting languages",
                "Языки следующей встречи",
            ),
        )
        .child(kit::help(
            theme,
            text(
                language,
                "This meeting keeps its languages. The next one starts with these.",
                "Текущая встреча идёт на прежних языках. Следующая начнётся с этими.",
            ),
        ))
        .child(
            Group::untitled()
                .row(answer_models_settings::render_answer_language(
                    self, id, true, frame, cx,
                ))
                .row_when(
                    self.local_whisper_preparation()
                        .map(|prep| whisper_language::render(self, prep, id, true, frame, cx)),
                )
                .build(theme),
        )
    }

    fn settings_layout(
        &self,
        settings: &SettingsSurface,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Div {
        let id = settings.id;
        let scope = settings.scope;
        let send = self.send.clone();
        let tabs = settings.tabs.clone();
        let tabs_scroll = settings.tabs_scroll.clone();
        let navigate = self.can_press_settings_tabs();
        // With the editor open, a switch first asks about its edits, so
        // focus stays on the current tab until the switch happens.
        let guarded = self.meeting_context.is_open();
        // Escape closes the innermost layer first: the editor question, then
        // the Disconnect confirmation, and only then the window.
        let inner_layer = if self.settings_guard_visible(settings) {
            Some(SettingsControl::ResolveGuard(id, GuardChoice::KeepEditing))
        } else {
            (settings.disconnect.is_some() && settings.section == SettingsSection::AnswerModels)
                .then_some(SettingsControl::ConfirmDisconnect(id, None))
        };
        panel_surface()
            .rounded_none()
            // The page scrolls to the window's edges; each part keeps its
            // own margin.
            .p_0()
            .gap_0()
            .on_key_down(move |event: &KeyDownEvent, window, cx| {
                let key = &event.keystroke;
                if event.is_held {
                    return;
                }
                let modifiers = key.modifiers;
                let plain = !modifiers.shift && !modifiers.alt && !modifiers.control;
                if key.key == "escape" && !modifiers.platform && plain {
                    if let Some(control) = inner_layer {
                        cx.stop_propagation();
                        let _ = send.send(Message::Settings(control));
                        return;
                    }
                }
                if key.key == "escape" || (key.key == "w" && modifiers.platform && plain) {
                    cx.stop_propagation();
                    let _ = send.send(Message::CloseSettingsWindow(id));
                    return;
                }
                if !navigate || matches!(scope, SettingsScope::MeetingAnswerLanguage) {
                    return;
                }
                // Cmd+1…7 open a section from anywhere in the window. The
                // arrow keys move between tabs while a tab has focus.
                let target = if modifiers.platform && plain {
                    SettingsSection::numbered(&key.key).filter(|section| scope.allows(*section))
                } else if !modifiers.platform && plain && (key.key == "left" || key.key == "right")
                {
                    SettingsSection::ALL
                        .into_iter()
                        .find(|section| {
                            tabs.get(section.index())
                                .is_some_and(|handle| handle.is_focused(window))
                        })
                        .and_then(|section| section.neighbour(scope, key.key == "right"))
                } else {
                    None
                };
                if let Some(section) = target {
                    cx.stop_propagation();
                    if !guarded {
                        if let Some(handle) = tabs.get(section.index()) {
                            window.focus(handle);
                        }
                        if let Some(position) = scope.tab_position(section) {
                            tabs_scroll.scroll_to_item(position);
                        }
                    }
                    let _ = send.send(Message::Settings(SettingsControl::Select(id, section)));
                }
            })
            // A meeting-only window shows one section, so it has no tabs.
            .when(!scope.is_meeting_only(), |layout| {
                layout.child(self.section_tabs(settings, frame, cx))
            })
    }

    /// The section tabs: icon and short name in a row of fixed height, from
    /// the page's left edge. At large text sizes, or when the window is too
    /// narrow for the names, every tab is an icon that keeps its place: the
    /// title below names the section, a tooltip and VoiceOver the others.
    fn section_tabs(
        &self,
        settings: &SettingsSurface,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Div {
        let theme = theme();
        let p = theme.palette;
        let language = self.settings_language();
        let id = settings.id;
        let percent = self.text_size.saved;
        let icons_only =
            icon_tabs(percent, language) || settings.tab_names_overflow(language, percent);
        let navigate = self.can_press_settings_tabs();
        let scroll = &settings.tabs_scroll;
        let viewport = scroll.bounds().size.width;
        let overflow = scroll.max_offset().width;
        let offset = -scroll.offset().x;
        let more_before = offset > px(0.5);
        let more_after = overflow - offset > px(0.5);
        let row = div()
            .id("settings-tabs")
            .flex()
            .flex_none()
            .gap(px(TAB_GAP))
            // Room for the focus ring inside the scrolling row.
            .p(px(TAB_ROW_PADDING))
            // A last resort for the narrowest windows: the row scrolls, and
            // choosing a section scrolls its tab into view.
            .overflow_x_scroll()
            .track_scroll(scroll)
            .children(
                settings_sections(language)
                    .filter(|(section, _)| settings.scope.allows(*section))
                    .map(|(section, name)| {
                        let selected = section == settings.section;
                        let action =
                            (navigate && !selected).then_some(SettingsControl::Select(id, section));
                        let tab = div()
                            .id(section.element_id())
                            .relative()
                            .flex()
                            .flex_none()
                            .flex_col()
                            .items_center()
                            .justify_center()
                            .gap(px(space::XXS))
                            .h(rems(if icons_only { 2.25 } else { 3.125 }))
                            .px(px(TAB_PADDING))
                            .min_w(rems(if icons_only {
                                ICON_TAB_MIN_WIDTH
                            } else {
                                NAMED_TAB_MIN_WIDTH
                            }))
                            .rounded(px(radius::CONTROL))
                            .text_size(type_size::caption())
                            .font_weight(FontWeight::MEDIUM)
                            .child(icon_sized(section.icon(), rems(TAB_ICON)).text_color(rgb(
                                if selected {
                                    p.accent
                                } else if navigate {
                                    p.muted
                                } else {
                                    p.disabled
                                },
                            )))
                            .when(!icons_only, |tab| {
                                tab.child(
                                    div()
                                        .whitespace_nowrap()
                                        .child(section.short_name(language)),
                                )
                            })
                            .when(icons_only, |tab| tab.tooltip(kit::tooltip(theme, name)))
                            .text_color(rgb(if selected {
                                p.ink
                            } else if navigate {
                                p.muted
                            } else {
                                p.disabled
                            }))
                            .when(selected, |tab| {
                                tab.bg(theme.soft_fill(Tone::Accent))
                                    .when(theme.contrast, |tab| {
                                        tab.border_1().border_color(rgb(p.accent_fill))
                                    })
                            })
                            .when_some(frame, |tab, frame| {
                                // The selected tab reads as selected, not
                                // dimmed, while the tabs can be pressed. A
                                // tab scrolled out of view keeps its node.
                                tab.child(frame.settings_tab_marker(
                                    section.target(),
                                    name.to_owned(),
                                    action,
                                    ControlState::option(selected, navigate),
                                ))
                            });
                        // An unselected tab has no fill of its own.
                        let focus = kit::focus_look(
                            theme,
                            selected.then(|| rgb(p.accent_soft)),
                            p.control_hover,
                            p.ink,
                        );
                        match (settings.tab_focus(section), navigate) {
                            (Some(handle), true) => tab
                                .track_focus(handle)
                                .focused(&focus)
                                .when_some(action, |tab, action| {
                                    // Only another section reacts to the
                                    // pointer; the selected tab stays as is.
                                    tab.cursor_pointer()
                                        .hover(move |style| style.bg(rgb(p.control_hover)))
                                        .on_click(cx.listener(move |view, _, _, _| {
                                            let _ = view.send.send(Message::Settings(action));
                                        }))
                                })
                                .when(action.is_none(), |tab| tab.cursor_default()),
                            _ => tab.cursor_default().tab_stop(false),
                        }
                    }),
            );
        // When the row scrolls, a fade and a chevron at each clipped edge
        // say that more tabs are there.
        let edge = |left: bool| {
            let solid = rgb(theme.palette.canvas);
            let fade = gpui::Rgba { a: 0., ..solid };
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .w(rems(1.5))
                .flex()
                .items_center()
                .when(left, |edge| edge.left_0().justify_start())
                .when(!left, |edge| edge.right_0().justify_end())
                .bg(gpui::linear_gradient(
                    if left { 90. } else { 270. },
                    gpui::linear_color_stop(solid, 0.35),
                    gpui::linear_color_stop(fade, 1.),
                ))
                .text_color(rgb(p.muted))
                .child(icon_sized(
                    if left {
                        Icon::ChevronLeft
                    } else {
                        Icon::ChevronRight
                    },
                    rems(0.75),
                ))
        };
        let measure = {
            let surface_scroll = scroll.clone();
            let names = settings.tab_names_width.clone();
            let shown = !icons_only;
            gpui::canvas(
                move |_, window, _| {
                    // The row has just been laid out. Remember the width the
                    // names need, and redraw once with icons when they do
                    // not fit.
                    let viewport = surface_scroll.bounds().size.width;
                    let overflow = surface_scroll.max_offset().width;
                    if viewport > px(0.) {
                        let needed = (overflow > px(0.5)).then_some(viewport + overflow);
                        if shown && names.get().map(|(_, _, width)| width) != needed {
                            names.set(needed.map(|width| (language, percent, width)));
                            if needed.is_some() {
                                window.refresh();
                            }
                        }
                    }
                },
                |_, (), _, _| {},
            )
            .absolute()
            .size_full()
        };
        div()
            .flex_none()
            .px(px(TABS_MARGIN))
            .pt(px(space::S))
            .pb(px(space::S))
            .child(
                div()
                    .relative()
                    .child(row)
                    .child(measure)
                    .when(viewport > px(0.) && more_before, |wrap| {
                        wrap.child(edge(true))
                    })
                    .when(viewport > px(0.) && more_after, |wrap| {
                        wrap.child(edge(false))
                    }),
            )
    }

    /// The footer under every page: the open-editor question or why the
    /// window is waiting, then Done, which closes Settings.
    fn settings_footer(
        &self,
        settings: &SettingsSurface,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Div {
        let language = self.settings_language();
        let tr = |english, russian| text(language, english, russian);
        let id = settings.id;
        let notice = self.settings_footer_notice(settings, frame, cx);
        // While the question about unsaved edits shows, its own buttons are
        // the way out, and a pending Hide for sharing cannot be closed.
        let asking = self.settings_guard_visible(settings);
        let done = (!asking && settings.sharing != SharingPreparation::Pending)
            .then_some(SettingsControl::Done(id));
        let (question, line) = match notice {
            Some(FooterNotice::Question { words, answers }) => (Some(words), Some(answers)),
            Some(FooterNotice::Hold(line)) => (None, Some(line)),
            None => (None, None),
        };
        let footer = div()
            .relative()
            .flex()
            .flex_col()
            .flex_none()
            .border_t_1()
            .border_color(theme().hairline())
            .px(px(PAGE_MARGIN))
            .py(px(space::M + space::XXS))
            .gap(px(space::M))
            .when(!theme().contrast, |footer| footer.child(page_fade()));
        // An open editor ends with its own way back and its one action.
        if settings.section == SettingsSection::ContextAndInstructions
            && self.meeting_context.is_open()
            && !asking
        {
            if let Some(surface) = self.context_surface(settings, frame) {
                return footer.child(meeting_context::render_ending(
                    &self.meeting_context,
                    language,
                    surface,
                    cx,
                ));
            }
        }
        footer.children(question.map(|question| *question)).child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_end()
                .gap(px(space::M))
                .children(line.map(|line| line.flex_1().min_w_0()))
                .child(done_button(tr("Done", "Готово"), id, done, frame, cx)),
        )
    }

    /// The open-editor question, or why the window is waiting.
    fn settings_footer_notice(
        &self,
        settings: &SettingsSurface,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Option<FooterNotice> {
        let theme = theme();
        let language = self.settings_language();
        let tr = |english, russian| text(language, english, russian);
        let id = settings.id;
        if let Some(leave) = settings
            .leave
            .filter(|_| self.settings_guard_visible(settings))
        {
            let can_save = self.meeting_context.can_save_before_leaving();
            let title = match (leave, can_save) {
                (PendingLeave::Section(_), true) => {
                    tr("Save your changes?", "Сохранить изменения?")
                }
                (PendingLeave::Section(_), false) => {
                    tr("Leave without saving?", "Выйти без сохранения?")
                }
                (_, true) => tr(
                    "Save your edits before closing Settings?",
                    "Сохранить правки перед закрытием настроек?",
                ),
                (_, false) => tr(
                    "Close Settings without saving?",
                    "Закрыть настройки без сохранения?",
                ),
            };
            // A fixed node, read before Discard as on screen.
            let save = can_save.then(|| {
                settings_button(
                    "settings-save-changes",
                    tr("Save", "Сохранить"),
                    Role::Primary,
                    None,
                    Some(SettingsControl::ResolveGuard(id, GuardChoice::Save)),
                    Target::SettingsSaveChanges,
                    frame,
                    cx,
                )
            });
            let body = if can_save {
                tr(
                    "You have edits that are not saved. Save them first, or discard them.",
                    "Есть несохранённые правки. Сохраните их или откажитесь от них.",
                )
            } else {
                tr(
                    "You have edits that are not saved, and they cannot be saved now. Discard them, or keep editing.",
                    "Есть несохранённые правки, но сейчас их нельзя сохранить. Откажитесь от них или продолжите редактирование.",
                )
            };
            let p = theme.palette;
            // At large text the title carries the question alone, so the
            // editor keeps its room in a short window.
            let large = self.uses_large_text();
            let words = div()
                .relative()
                .flex()
                .flex_none()
                .items_start()
                .gap(px(space::M))
                .when_some(frame, |question, frame| {
                    question.child(frame.marker(
                        Target::SettingsLeaveStatus,
                        title.into(),
                        Some(format!("{title} {body}")),
                    ))
                })
                .child(
                    icon_sized(Icon::Warning, rems(1.125))
                        .mt(rems(0.125))
                        .text_color(rgb(p.tone(Tone::Warning))),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .child(kit::heading(theme, title))
                        .when(!large, |words| words.child(kit::help(theme, body))),
                );
            let answers = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(space::M))
                .children(save)
                .child(settings_button(
                    "settings-discard-changes",
                    tr("Discard changes", "Не сохранять"),
                    Role::DestructiveQuiet,
                    None,
                    Some(SettingsControl::ResolveGuard(id, GuardChoice::Discard)),
                    Target::SettingsDiscardChanges,
                    frame,
                    cx,
                ))
                .child(settings_button(
                    "settings-keep-editing",
                    tr("Keep editing", "Продолжить редактирование"),
                    Role::Quiet,
                    None,
                    Some(SettingsControl::ResolveGuard(id, GuardChoice::KeepEditing)),
                    Target::SettingsKeepEditing,
                    frame,
                    cx,
                ));
            return Some(FooterNotice::Question {
                words: Box::new(words),
                answers: Box::new(answers),
            });
        }
        let hold = self.settings_navigation_hold()?;
        let copy = hold.copy(language);
        Some(FooterNotice::Hold(Box::new(
            kit::working_line(theme, "settings-hold", copy)
                .flex_none()
                .relative()
                .when_some(frame, |line, frame| {
                    line.child(frame.marker(
                        Target::SettingsLeaveStatus,
                        copy.into(),
                        Some(copy.into()),
                    ))
                }),
        )))
    }

    /// What the instructions and profiles editors need of this window, once
    /// its text field is in place.
    fn context_surface<'a>(
        &self,
        settings: &'a SettingsSurface,
        frame: Option<&'a AccessibilityFrame>,
    ) -> Option<meeting_context::ContextSurface<'a>> {
        settings
            .instructions_slot
            .as_ref()
            .map(|field| meeting_context::ContextSurface {
                id: settings.id,
                field,
                scroll: &settings.context_scroll,
                accessibility: frame,
                question: self.settings_guard_visible(settings),
                reload_failed: settings.context_reload_failed,
            })
    }

    fn context_page(
        &self,
        settings: &SettingsSurface,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let theme = theme();
        let language = self.settings_language();
        let tr = |english, russian| text(language, english, russian);
        let id = settings.id;
        let body = page(
            SettingsSection::ContextAndInstructions,
            language,
            "settings-context-content",
        );
        let context = &self.meeting_context;
        if !context.is_open() && (!context.available() || context.requires_reload()) {
            // A save Freely could not confirm is not a failed read: say
            // which one happened.
            let (title, detail) = if context.available() && !context.read_failed() {
                (
                    tr("Couldn't confirm the last save", "Не удалось подтвердить сохранение"),
                    tr(
                        "Freely couldn't confirm the last save. Refresh to see what is saved.",
                        "Freely не удалось подтвердить последнее сохранение. Обновите, чтобы увидеть сохранённое.",
                    ),
                )
            } else {
                (
                    tr("Instructions aren't available", "Инструкции недоступны"),
                    tr(
                        "Freely couldn't read your saved instructions and profiles. Refresh them to continue.",
                        "Freely не удалось прочитать сохранённые инструкции и профили. Обновите их, чтобы продолжить.",
                    ),
                )
            };
            let failed = settings.context_reload_failed.then(|| {
                tr(
                    "Freely still can't read the saved instructions. Check that the disk is available, then try again.",
                    "Freely по-прежнему не может прочитать сохранённые инструкции. Проверьте, что диск доступен, и повторите попытку.",
                )
            });
            let spoken = match failed {
                Some(failed) => format!("{} {failed}", joined(title, detail)),
                None => joined(title, detail),
            };
            return body.child(
                kit::card(theme)
                    .relative()
                    .flex_none()
                    .items_center()
                    .py(px(space::XXL))
                    .when_some(frame, |card, frame| {
                        card.child(frame.marker(
                            Target::SettingsContextEmpty,
                            title.into(),
                            Some(spoken),
                        ))
                    })
                    .child(kit::empty_state(theme, Icon::Document, title, detail))
                    .child(settings_button(
                        "settings-reload-context",
                        tr("Refresh", "Обновить"),
                        Role::Primary,
                        Some(Icon::Refresh),
                        (!self.session_running).then_some(SettingsControl::ReloadContext(id)),
                        Target::SettingsReloadContext,
                        frame,
                        cx,
                    ))
                    .when_some(failed, |card, failed| {
                        card.child(kit::status_line(theme, Tone::Danger, failed))
                    }),
            );
        }
        let Some(surface) = self.context_surface(settings, frame) else {
            return body.child(kit::working_line(
                theme,
                "settings-context-loading",
                tr("Loading instructions…", "Загружаем инструкции…"),
            ));
        };
        if context.is_open() {
            return body.children(meeting_context::render(context, language, surface, cx));
        }
        let custom = context.custom_profile_selected();
        let preset = context
            .saved_preset()
            .map(|preset| meeting_context::preset_label(preset, language));
        let instructions = match preset {
            Some(preset) => preset.to_owned(),
            None if custom => tr(
                "Replaced by your own profile.",
                "Вместо них действует ваш профиль.",
            )
            .to_owned(),
            None => tr("None chosen", "Не выбраны").to_owned(),
        };
        let profiles = if custom {
            tr(
                "Your own profile is chosen for the next meeting.",
                "Для следующей встречи выбран ваш профиль.",
            )
        } else {
            tr(
                "Your own instructions for each kind of meeting.",
                "Свои инструкции для разных встреч.",
            )
        };
        body.child(
            group(tr("Next meeting", "Следующая встреча"))
                .row(setting(
                    theme,
                    tr("Instructions for the AI", "Инструкции для ИИ"),
                    Some(instructions.into()),
                    meeting_context::context_button(
                        "settings-edit-instructions",
                        tr("Edit instructions", "Изменить инструкции"),
                        Role::Secondary,
                        meeting_context::Action::Open,
                        surface,
                        cx,
                    ),
                ))
                .row(setting(
                    theme,
                    tr("Your profiles", "Ваши профили"),
                    Some(profiles.into()),
                    meeting_context::context_button(
                        "settings-edit-profiles",
                        tr("Edit profiles", "Изменить профили"),
                        Role::Secondary,
                        meeting_context::Action::OpenProfiles,
                        surface,
                        cx,
                    ),
                ))
                .build(theme),
        )
    }

    fn privacy_page(
        &self,
        settings: &SettingsSurface,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let theme = theme();
        let language = self.settings_language();
        let tr = |english, russian| text(language, english, russian);
        let id = settings.id;
        let recovery = self.display_share_recovery;
        let unlock = DISPLAY_SHARE_UNLOCK_SHORTCUT.label();
        let show = DISPLAY_SHARE_SHOW_SHORTCUT.label();
        let recovery_text = match language {
            MeetingLanguage::English => format!(
                "After sharing, press {unlock} to unlock Freely. Then press {show} to show its windows."
            ),
            MeetingLanguage::Russian => format!(
                "После показа нажмите {unlock}, чтобы снять блокировку Freely. Затем нажмите {show}, чтобы открыть его окна."
            ),
        };
        let pending = settings.sharing == SharingPreparation::Pending;
        let (tone, status) = match settings.sharing {
            SharingPreparation::Available if recovery.verified() => (
                Tone::Success,
                tr(
                    "Both recovery shortcuts work. You can now hide Freely.",
                    "Оба сочетания проверены. Теперь можно скрыть Freely.",
                ),
            ),
            SharingPreparation::Available if recovery.checking && recovery.shortcuts_available => (
                Tone::Accent,
                tr(
                    "Press both shortcuts now to test them.",
                    "Нажмите оба сочетания, чтобы проверить их.",
                ),
            ),
            SharingPreparation::Available if recovery.checking => (
                Tone::Warning,
                tr(
                    "Allow Accessibility access in macOS to test the extra recovery shortcuts.",
                    "Разрешите универсальный доступ в macOS, чтобы проверить сочетания для возврата.",
                ),
            ),
            SharingPreparation::Available => (
                Tone::Neutral,
                tr(
                    "Test the recovery shortcuts before hiding Freely.",
                    "Проверьте сочетания для возврата, прежде чем скрывать Freely.",
                ),
            ),
            SharingPreparation::Pending => (Tone::Accent, tr("Hiding Freely…", "Скрываем Freely…")),
            SharingPreparation::Failed => (
                Tone::Danger,
                tr(
                    "Freely could not enable the display sharing lock. Try again.",
                    "Не удалось включить блокировку для показа экрана. Повторите попытку.",
                ),
            ),
        };
        let on = self.capture_privacy;
        let control = MeetingPanelControl::SetCapturePrivacy(!on);
        let switch_label = tr(
            "Hide Freely from screenshots and recordings",
            "Скрывать Freely на снимках и записях экрана",
        );
        // VoiceOver reads the visible label and the switch's on or off
        // state. The main panel's privacy pill keeps its own words.
        let switch = switch_row(
            theme,
            "capture-privacy",
            switch_label,
            Some(
                tr(
                    "Freely asks macOS to leave out all its windows, Presentation too, until you turn this off or quit.",
                    "Freely просит macOS не показывать все свои окна, включая презентацию, пока вы это не выключите или не выйдете.",
                )
                .into(),
            ),
            on,
            true,
        )
        .on_click(cx.listener(move |view, _, _, _| {
            let _ = view.send.send(control.message());
        }))
        .when_some(frame, |switch, frame| {
            switch.child(frame.settings_panel_marker(
                Target::SettingsCapturePrivacy,
                switch_label.to_owned(),
                Some(control),
                Some(self.privacy_warning()),
                ControlState::check(on),
            ))
        });
        // It matters while privacy is on; before that it is a plain fact.
        let limit = tr(
            "A video can still show Freely, even when a screenshot doesn't. Check the recording or ask what others see.",
            "На видео Freely всё равно может быть виден, даже если на снимке его нет. Проверьте запись или спросите, что видят другие.",
        );
        let limit_line = caution(theme, if on { Tone::Warning } else { Tone::Neutral }, limit);
        let step_state = |done: bool, active: bool| {
            if done {
                (Tone::Success, tr("Works", "Работает"))
            } else if active {
                (Tone::Accent, tr("Waiting for the keys", "Ждём нажатия"))
            } else {
                (Tone::Neutral, tr("Not tested", "Не проверено"))
            }
        };
        let testing = recovery.checking && recovery.shortcuts_available;
        let unlock_step = format!("{} {unlock}", tr("Press", "Нажмите"));
        let show_step = format!("{} {show}", tr("Press", "Нажмите"));
        // The status value carries both steps, so each change is announced.
        let status_value = format!(
            "{status} {unlock_step}: {}. {show_step}: {}. {recovery_text}",
            step_state(recovery.unlock_tested, testing).1,
            step_state(recovery.show_tested, testing).1,
        );
        // A step names what its keys do; whether they were tested stands
        // beside them, with a mark once it matters.
        let step = |done: bool, title: &'static str, keys: String| {
            let (tone, state) = step_state(done, testing);
            let state = match tone {
                Tone::Neutral => kit::row_detail(theme, state),
                Tone::Success => div()
                    .flex()
                    .items_center()
                    .gap(px(space::XS))
                    .text_size(type_size::caption())
                    .text_color(rgb(theme.palette.tone(tone)))
                    .child(icon_sized(Icon::Success, rems(0.875)))
                    .child(state),
                _ => kit::chip(theme, tone, state),
            };
            setting(
                theme,
                title,
                None,
                div()
                    .flex()
                    .items_center()
                    .gap(px(space::M))
                    .child(state)
                    .child(kit::keycap(theme, keys)),
            )
        };
        let can_hide = self.can_prepare_display_share() && !pending;
        let test = if recovery.checking && !recovery.shortcuts_available {
            Some(settings_button(
                "settings-enable-sharing-recovery",
                tr(
                    "Enable recovery shortcuts",
                    "Включить сочетания для возврата",
                ),
                Role::Secondary,
                None,
                (!pending).then_some(SettingsControl::EnablePrivacyRecovery(id)),
                Target::SettingsEnablePrivacyRecovery,
                frame,
                cx,
            ))
        } else if !recovery.checking {
            Some(settings_button(
                "settings-test-sharing-recovery",
                tr(
                    "Test recovery shortcuts",
                    "Проверить сочетания для возврата",
                ),
                Role::Secondary,
                None,
                (!pending).then_some(SettingsControl::TestPrivacyRecovery(id)),
                Target::SettingsTestPrivacyRecovery,
                frame,
                cx,
            ))
        } else {
            None
        };
        // A passed test stays until the next one starts.
        let cancel = (recovery.checking && !recovery.verified()).then(|| {
            settings_button(
                "settings-cancel-sharing-test",
                tr("Cancel test", "Отменить проверку"),
                Role::Quiet,
                None,
                (!pending).then_some(SettingsControl::CancelPrivacyTest(id)),
                Target::SettingsCancelPrivacyTest,
                frame,
                cx,
            )
        });
        page(
            SettingsSection::Privacy,
            language,
            "sharing-privacy-settings",
        )
        .child(
            group(tr("Screenshots and recordings", "Снимки и записи экрана"))
                .row(
                    div().flex().flex_col().flex_none().child(switch).child(
                        switch_note(limit_line).relative().when_some(frame, |row, frame| {
                            row.child(frame.marker(
                                Target::SettingsCaptureNotice,
                                limit.into(),
                                None,
                            ))
                        }),
                    ),
                )
                .build(theme),
        )
        .child(
            group(tr("Sharing your display", "Показ всего экрана"))
                .row(
                    row().child(kit::help(
                        theme,
                        tr(
                            "Hide every Freely window while others see your display. Two shortcuts bring them back.",
                            "Скройте все окна Freely, пока другие видят ваш экран. Их вернут два сочетания.",
                        ),
                    )),
                )
                .row(step(
                    recovery.unlock_tested,
                    tr("First, unlock Freely", "Сначала разблокируйте Freely"),
                    unlock,
                ))
                .row(step(
                    recovery.show_tested,
                    tr("Then show its windows", "Затем покажите его окна"),
                    show,
                ))
                .row(
                    row()
                        .child(kit::status_line(theme, tone, status).relative().when_some(
                            frame,
                            |row, frame| {
                                row.child(frame.marker(
                                    Target::SettingsPrivacyStatus,
                                    status.into(),
                                    Some(status_value),
                                ))
                            },
                        ))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(px(space::M))
                                .children(test)
                                .children(cancel)
                                .child(settings_button(
                                    "settings-hide-for-sharing",
                                    tr(
                                        "Hide Freely for full-display sharing",
                                        "Скрыть Freely для показа всего экрана",
                                    ),
                                    Role::Primary,
                                    Some(Icon::Hide),
                                    can_hide.then_some(SettingsControl::HideForSharing(id)),
                                    Target::SettingsHideForSharing,
                                    frame,
                                    cx,
                                )),
                        ),
                )
                .build(theme),
        )
    }

    fn render_settings_speech(
        &self,
        id: WindowId,
        accessibility: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let theme = theme();
        let language = self.settings_language();
        let tr = |english, russian| text(language, english, russian);
        let body = page(
            SettingsSection::SoundAndSpeech,
            language,
            "settings-speech-controls",
        );
        let Some(prep) = self.preparation.as_ref() else {
            return body.child(kit::working_line(
                theme,
                "settings-speech-loading",
                tr("Loading sound settings…", "Загружаем настройки звука…"),
            ));
        };
        body.child(self.speech_options(prep, id, accessibility, cx))
    }

    fn speech_options(
        &self,
        prep: &Preparation,
        id: WindowId,
        accessibility: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Div {
        let theme = theme();
        let language = prep.choices.interface_language;
        let tr = |english, russian| text(language, english, russian);
        let local = self.cloud_speech.saved.is_none();
        let whisper = matches!(prep.local_speech, DesktopLocalSpeechModel::Whisper { .. });
        let lists = preparation::sound_and_speech_options(prep, self, id, accessibility);
        // The rows of a list bring their own margin, so their words line up
        // with those of the other rows.
        let list = |list: Div| row().px(px(ROW_INSET)).child(list);
        let on_this_mac = local.then(|| {
            let language_row = if whisper {
                whisper_language::render(self, prep, id, false, accessibility, cx)
            } else {
                setting(
                    theme,
                    tr("Speech language", "Язык речи"),
                    None,
                    kit::help(
                        theme,
                        tr("Detected automatically", "Определяется автоматически"),
                    ),
                )
            };
            let card =
                group(tr("Transcription on this Mac", "Расшифровка на этом Mac")).row(language_row);
            match lists.models.map(list) {
                Some(models) => card.list(models),
                None => card,
            }
            .build(theme)
        });
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(space::XL + space::XS))
            .child(kit::help(
                theme,
                tr(
                    "Sources and speech language apply when you start the next meeting.",
                    "Источники и язык речи применятся при запуске следующей встречи.",
                ),
            ))
            .child(
                group(tr("What Freely hears", "Что слышит Freely"))
                    .list(list(lists.sources))
                    .build(theme),
            )
            .children(on_this_mac)
            .child(
                group(tr("Cloud transcription", "Облачная расшифровка"))
                    .row_when((!local && self.asks_speech_language(prep)).then(|| {
                        whisper_language::render(self, prep, id, false, accessibility, cx)
                    }))
                    .row(setting(
                        theme,
                        if local {
                            tr("Off", "Выключена")
                        } else {
                            tr("On", "Включена")
                        },
                        Some(match self.cloud_speech.saved.as_ref() {
                            Some(saved) => super::cloud_speech_ui::summary(saved, language).into(),
                            None => tr(
                                "Speech is turned into text on this Mac.",
                                "Речь превращается в текст на этом Mac.",
                            )
                            .into(),
                        }),
                        settings_button(
                            "settings-configure-cloud-speech",
                            if local {
                                tr(
                                    "Set up cloud transcription",
                                    "Настроить облачную расшифровку",
                                )
                            } else {
                                tr(
                                    "Change cloud transcription",
                                    "Изменить облачную расшифровку",
                                )
                            },
                            Role::Secondary,
                            None,
                            Some(SettingsControl::ConfigureCloudSpeech(id)),
                            Target::SettingsConfigureCloudSpeech,
                            accessibility,
                            cx,
                        ),
                    ))
                    .build(theme),
            )
    }

    fn diagnostics_page(
        &self,
        id: WindowId,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let theme = theme();
        let language = self.settings_language();
        let tr = |english, russian| text(language, english, russian);
        let list = |heading: &'static str, items: [String; 3], glyph: Icon, color: u32| {
            row()
                .gap(px(space::S))
                .child(kit::row_title(theme, heading))
                .children(items.map(move |item| {
                    div()
                        .flex()
                        .items_start()
                        .gap(px(space::M))
                        .text_color(rgb(theme.palette.muted))
                        .child(
                            icon_sized(glyph, rems(0.875))
                                .mt(rems(0.1875))
                                .text_color(rgb(color)),
                        )
                        .child(div().flex_1().min_w_0().child(item))
                }))
        };
        let contents = super::diagnostics::report_contents(language);
        // The page lists read the same as the banner after a failed start.
        // "Never" starts each item there; under its own heading it is not
        // repeated.
        let never = |item: &'static str| {
            let words = item.split_once(": ").map_or(item, |(_, rest)| rest);
            let mut letters = words.chars();
            letters
                .next()
                .map(|first| first.to_uppercase().chain(letters).collect::<String>())
                .unwrap_or_default()
        };
        let excluded = contents.excluded.map(never);
        let spoken = format!(
            "{} {} {} {}",
            tr("What the report contains:", "Что входит в отчёт:"),
            contents.included.join(" "),
            tr("Never included:", "Никогда не входит:"),
            excluded.join(" "),
        );
        page(
            SettingsSection::Diagnostics,
            language,
            "settings-diagnostics-content",
        )
        .child(
            Group::untitled()
                .row(
                    list(
                        tr("What the report contains", "Что входит в отчёт"),
                        contents.included.map(str::to_owned),
                        Icon::Check,
                        theme.palette.tone(Tone::Success),
                    )
                    .when_some(frame, |contents, frame| {
                        contents.child(frame.marker(
                            Target::SettingsDiagnosticsContents,
                            tr("What the report contains", "Что входит в отчёт").into(),
                            Some(spoken),
                        ))
                    }),
                )
                .row(list(
                    tr("Never included", "Никогда не входит"),
                    excluded,
                    Icon::Close,
                    theme.palette.muted,
                ))
                .row(
                    row()
                        .child(kit::help(
                            theme,
                            tr(
                                "Freely saves the report only where you choose and never sends it. Attach it yourself when you report a problem.",
                                "Freely сохраняет отчёт только туда, куда вы укажете, и никуда его не отправляет. Приложите его сами, когда сообщаете о проблеме.",
                            ),
                        ))
                        .child(self.diagnostics_controls(
                            language,
                            DiagnosticsOrigin::Settings(id),
                            frame,
                            cx,
                        )),
                )
                .build(theme),
        )
    }

    fn about_page(
        &self,
        id: WindowId,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let theme = theme();
        let language = self.settings_language();
        let tr = |english, russian| text(language, english, russian);
        let version = format!("{} {}", tr("Version", "Версия"), env!("CARGO_PKG_VERSION"));
        let checking = matches!(self.update_notice, Some(UpdateNotice::Checking));
        // A found update makes the release page the main action.
        let available = matches!(
            self.update_notice,
            Some(UpdateNotice::Finished(UpdateStatus::Available(_)))
        );
        let (tone, status) = update_status(self.update_notice.as_ref(), language);
        let status_line = if checking {
            kit::working_line(theme, "settings-update-check", status.clone())
        } else if self.update_notice.is_none() {
            kit::row_detail(theme, status.clone())
        } else {
            kit::status_line(theme, tone, status.clone())
        };
        page(SettingsSection::About, language, "settings-about-content").child(
            Group::untitled()
                .row(
                    row()
                        .flex_row()
                        .items_center()
                        .justify_start()
                        .gap(px(space::L))
                        .py(px(space::L))
                        .child(kit::mark(theme, kit::Pulse::Alive))
                        .child(kit::row_text(theme, "Freely", Some(version.clone())))
                        .when_some(frame, |row, frame| {
                            row.child(frame.marker(
                                Target::AboutVersion,
                                version.clone(),
                                Some(version.clone()),
                            ))
                        }),
                )
                .row(
                    row().child(labelled(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(space::XXS))
                            .child(kit::row_title(theme, tr("Updates", "Обновления")))
                            .child(status_line.relative().when_some(frame, |row, frame| {
                                row.child(frame.marker(
                                    Target::UpdateStatus,
                                    status.to_string(),
                                    Some(status.to_string()),
                                ))
                            })),
                        settings_button(
                            "settings-check-updates",
                            tr("Check for updates", "Проверить обновления"),
                            if available {
                                Role::Secondary
                            } else {
                                Role::Primary
                            },
                            None,
                            (!checking && !self.session_running)
                                .then_some(SettingsControl::CheckUpdates(id)),
                            Target::CheckUpdates,
                            frame,
                            cx,
                        ),
                    )),
                )
                .row(setting(
                    theme,
                    tr("New versions", "Новые версии"),
                    Some(
                        tr(
                            "Freely does not update itself. New versions are on the release page.",
                            "Freely не обновляется сам. Новые версии лежат на странице выпуска.",
                        )
                        .into(),
                    ),
                    settings_button(
                        "settings-open-releases",
                        tr("Open release page", "Открыть страницу выпуска"),
                        if available {
                            Role::Primary
                        } else {
                            Role::Secondary
                        },
                        Some(Icon::External),
                        Some(SettingsControl::OpenReleases(id)),
                        Target::OpenReleases,
                        frame,
                        cx,
                    ),
                ))
                .build(theme),
        )
    }
}

/// Lets a scrolling page sink into the footer instead of being cut by it.
/// The page keeps this much room under its last card.
fn page_fade() -> Div {
    let solid = rgb(theme().palette.canvas);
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
        ))
}

/// What the Settings footer says above and beside Done.
enum FooterNotice {
    /// The question about unsaved edits above, its buttons beside Done.
    Question { words: Box<Div>, answers: Box<Div> },
    /// Why the window waits, on the same line as Done.
    Hold(Box<Div>),
}

/// A page body: its title once, then its groups. It scrolls between the tabs
/// and the footer.
pub(super) fn page(
    section: SettingsSection,
    language: MeetingLanguage,
    id: &'static str,
) -> Stateful<Div> {
    page_titled(id, section.name(language))
}

fn page_titled(id: &'static str, title: &'static str) -> Stateful<Div> {
    let theme = theme();
    div()
        .id(id)
        .flex()
        .flex_col()
        .flex_none()
        .gap(px(space::XL + space::XS))
        // Not `flex_none`: the layout engine multiplies the negative margin of
        // an item that cannot shrink, and the page would end too early.
        .child(pages::whole(kit::title(theme, title).mb(px(-space::S))))
}

/// The last update check as a toned status line.
fn update_status(notice: Option<&UpdateNotice>, language: MeetingLanguage) -> (Tone, SharedString) {
    let tr = |english, russian| text(language, english, russian);
    match notice {
        None => (
            Tone::Neutral,
            tr(
                "Freely checks the public release page only when you ask.",
                "Freely проверяет страницу выпусков только по вашей просьбе.",
            )
            .into(),
        ),
        Some(UpdateNotice::Checking) => (
            Tone::Accent,
            tr("Checking for updates…", "Проверяем обновления…").into(),
        ),
        Some(UpdateNotice::Finished(UpdateStatus::Current)) => (
            Tone::Success,
            tr(
                "Freely is up to date.",
                "Установлена актуальная версия Freely.",
            )
            .into(),
        ),
        Some(UpdateNotice::Finished(UpdateStatus::Available(tag))) => (
            Tone::Accent,
            format!(
                "{} {tag}. {}",
                tr("New version", "Новая версия"),
                tr(
                    "Open the release page to download it.",
                    "Откройте страницу выпуска, чтобы скачать её.",
                )
            )
            .into(),
        ),
        Some(UpdateNotice::Finished(UpdateStatus::Unpublished)) => (
            Tone::Neutral,
            tr(
                "No stable release is published yet.",
                "Стабильный выпуск ещё не опубликован.",
            )
            .into(),
        ),
        Some(UpdateNotice::Failed) => (
            Tone::Danger,
            tr(
                "Couldn't check for updates. Check your internet connection and try again.",
                "Не удалось проверить обновления. Проверьте интернет и повторите попытку.",
            )
            .into(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_update_result_has_a_toned_status_in_both_languages() {
        let notices = [
            None,
            Some(UpdateNotice::Checking),
            Some(UpdateNotice::Finished(UpdateStatus::Current)),
            Some(UpdateNotice::Finished(UpdateStatus::Available(
                "v1.3.0".into(),
            ))),
            Some(UpdateNotice::Finished(UpdateStatus::Unpublished)),
            Some(UpdateNotice::Failed),
        ];
        for language in [MeetingLanguage::English, MeetingLanguage::Russian] {
            for notice in &notices {
                let (tone, status) = update_status(notice.as_ref(), language);
                assert!(!status.is_empty());
                assert_eq!(
                    tone == Tone::Danger,
                    matches!(notice, Some(UpdateNotice::Failed))
                );
            }
        }
        let (_, available) = update_status(
            Some(&UpdateNotice::Finished(UpdateStatus::Available(
                "v1.3.0".into(),
            ))),
            MeetingLanguage::English,
        );
        assert!(available.contains("v1.3.0"));
    }

    #[test]
    fn tabs_drop_their_names_earlier_for_longer_russian_names() {
        for (percent, english, russian) in [
            (100, false, false),
            (125, false, true),
            (150, true, true),
            (200, true, true),
        ] {
            assert_eq!(icon_tabs(percent, MeetingLanguage::English), english);
            assert_eq!(icon_tabs(percent, MeetingLanguage::Russian), russian);
        }
    }

    /// The width in points that `count` icon-only tabs need at `rem`
    /// points per rem, with the gaps between them and the row's padding.
    fn icon_tabs_width(rem: f32, count: usize) -> f32 {
        let tab = (ICON_TAB_MIN_WIDTH * rem).max(TAB_ICON * rem + 2. * TAB_PADDING);
        count as f32 * tab + count.saturating_sub(1) as f32 * TAB_GAP + 2. * TAB_ROW_PADDING
    }

    #[test]
    fn all_seven_icon_tabs_fit_the_narrowest_window_at_200_percent_text() {
        use crate::appearance::DEFAULT_REM;
        let count = SettingsSection::ALL.len();
        let available = crate::settings_window::MIN_WIDTH - 2. * TABS_MARGIN;
        for percent in freely_storage::TEXT_SIZE_PERCENT_CHOICES {
            let rem = DEFAULT_REM * f32::from(percent) / 100.;
            assert!(
                icon_tabs_width(rem, count) <= available,
                "{count} icon tabs need {} points at {percent}% but the narrowest window has {available}",
                icon_tabs_width(rem, count)
            );
        }
        // At 200% the icon and its padding fit inside the narrowest tab, and
        // the named-tab minimum would not have fitted all seven.
        let rem = DEFAULT_REM * 2.;
        assert!(TAB_ICON * rem + 2. * TAB_PADDING <= ICON_TAB_MIN_WIDTH * rem);
        assert!(count as f32 * NAMED_TAB_MIN_WIDTH * rem > available);
    }

    fn rows(spans: &[(f32, f32)]) -> Vec<Bounds<Pixels>> {
        let row = |(top, bottom): &(f32, f32)| {
            Bounds::from_corners(
                gpui::point(px(20.), px(*top)),
                gpui::point(px(600.), px(*bottom)),
            )
        };
        spans.iter().map(row).collect()
    }

    fn shown(before: &[(f32, f32)], now: &[(f32, f32)], view: (f32, f32)) -> Option<(f32, f32)> {
        grown(&rows(before), &rows(now), rows(&[view])[0])
            .map(|(_, part)| (part.top().into(), part.bottom().into()))
    }

    #[test]
    fn a_pressed_row_is_shown_with_all_that_opened() {
        // Disconnect at 125 percent. Its question ends under the edge.
        let view = (81., 523.);
        let page = [(168., 222.), (223., 298.), (299., 354.), (355., 428.)];
        let asked = [page[0], page[1], page[2], (355., 535.)];
        assert_eq!(shown(&page, &asked, view), Some((355., 535.)));
        // Connect another AI at 175 percent. The ways to connect open under
        // it, and Disconnect comes after them.
        let view = (80., 506.);
        let page = [(190., 268.), (269., 423.), (424., 505.), (506., 590.)];
        let mut opened = vec![page[0], page[1], (424., 571.)];
        opened.extend([(572., 727.), (728., 883.), (884., 968.)]);
        assert_eq!(shown(&page, &opened, view), Some((424., 883.)));
        // Closing them, or the question, moves nothing.
        assert_eq!(shown(&opened, &page, view), None);
        assert_eq!(shown(&asked, &page, view), None);
    }

    #[test]
    fn the_new_line_of_a_row_that_is_taller_than_the_page_is_shown() {
        // The top of the row is out of sight, and an error comes at its end.
        let view = (80., 360.);
        assert_eq!(
            shown(&[(40., 350.)], &[(40., 390.)], view),
            Some((350., 390.))
        );
    }

    #[test]
    fn a_page_stays_where_it_is_when_nobody_pressed_a_row_in_it() {
        let view = (80., 500.);
        let page = [(100., 200.), (201., 300.), (560., 620.)];
        // Nothing changed, or a row grew that is not in sight.
        assert_eq!(shown(&page, &page, view), None);
        let below = [page[0], page[1], (560., 680.)];
        assert_eq!(shown(&page, &below, view), None);
        // A press in the card above moved this one, and its edges fell on
        // other pixels. Beside the pressed row they count as little.
        assert_eq!(shown(&[(480., 665.)], &[(810.5, 996.)], view), None);
        let pressed = [page[0], (201., 420.), (680., 740.5)];
        assert_eq!(shown(&page, &pressed, view), Some((201., 420.)));
        // Another width, or another language, makes more than one row taller.
        let taller = [(100., 220.), (221., 340.), (600., 680.)];
        assert_eq!(shown(&page, &taller, view), None);
        let narrow = gpui::size(px(400.), px(130.));
        let row = Bounds::new(rows(&page)[0].origin, narrow);
        assert_eq!(grown(&rows(&page[..1]), &[row], rows(&[view])[0]), None);
    }

    #[test]
    fn stacked_segmented_tracks_hug_their_segments() {
        // Kit tracks stretch across a card when they are stacked in it; a
        // hugging track keeps to its segments, as in a form row.
        let mut track = hugging(kit::segmented(theme()));
        assert_eq!(track.style().align_self, Some(gpui::AlignSelf::FlexStart));
        assert_eq!(kit::segmented(theme()).style().align_self, None);
    }

    #[test]
    fn controls_can_mount_with_and_without_an_action() {
        let theme = theme();
        for available in [false, true] {
            let _ = switch_row(theme, "switch", "Title", None, true, available);
        }
        let _ = page(SettingsSection::About, MeetingLanguage::Russian, "page");
    }
}
