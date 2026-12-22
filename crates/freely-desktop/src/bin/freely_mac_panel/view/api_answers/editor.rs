//! What every connection editor is made of: one question on the open sky,
//! rows and fields under it, and the water with the way back and the one
//! next step. An editor shows one step at a time, and its Back undoes one.
use crate::appearance::{scaled_length, DEFAULT_REM, ENDPOINT_FIELD_HEIGHT, ENDPOINT_LABEL_WIDTH};
use crate::native::meeting_accessibility::{Choice, ControlState, Frame, Target};
use crate::native::provider_fields::{Field, ProviderFields};
use crate::official_page::OfficialPage;
use crate::preparation::page::{self, Adaptive, Fit, Water, MARGIN};
use crate::preparation::Preparation;
use crate::settings_window::SettingsSection;
use crate::view::meeting::text_width;
use crate::view::{meant, text, PanelView};
use freely_desktop::icons::{icon_sized, Icon};
use freely_desktop::kit::{self, Mark, Role, Size, States};
use freely_desktop::theme::{radius, space, text as type_size, Tone};
use freely_mac_host::protocol::MeetingLanguage;
use gpui::{
    div, point, prelude::*, px, rems, rgb, AnyElement, Context, Div, MouseButton, ScrollHandle,
    SharedString, Stateful,
};
use std::cell::RefCell;

/// Models per catalog page, the same in every editor.
pub(crate) const PAGE_SIZE: usize = 8;

pub(crate) type Shelf = freely_desktop::model_list::Shelf<PAGE_SIZE>;

/// The screen an editor returns to. Recorded when the editor opens.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Origin {
    #[default]
    Setup,
    MeetingSetup,
    /// The Settings window opened the editor from this section. Back
    /// closes the editor and opens Settings there again.
    Settings(SettingsSection),
}

impl Origin {
    pub(crate) fn of(view: &PanelView) -> Self {
        if view
            .preparation
            .as_ref()
            .is_some_and(Preparation::is_preparing)
        {
            Self::MeetingSetup
        } else {
            Self::Setup
        }
    }

    /// The full name of Back where it leaves the editor. The button itself
    /// says only its first word.
    pub(crate) fn back_label(self, language: MeetingLanguage) -> &'static str {
        match self {
            Self::Setup => text(language, "Back to setup", "Назад к настройке"),
            Self::MeetingSetup => text(
                language,
                "Back to meeting setup",
                "Назад к подготовке встречи",
            ),
            Self::Settings(_) => text(language, "Back to Settings", "Назад к настройкам"),
        }
    }

    /// The Settings section Back returns to, for an editor that
    /// Settings opened.
    pub(crate) fn settings_section(self) -> Option<SettingsSection> {
        match self {
            Self::Settings(section) => Some(section),
            Self::Setup | Self::MeetingSetup => None,
        }
    }
}

/// The step that runs the test and, once it passes, puts the model to use.
pub(crate) fn use_model(language: MeetingLanguage) -> &'static str {
    text(language, "Use this model", "Использовать модель")
}

/// The same where the page is about a server or a service.
pub(crate) fn test_and_connect(language: MeetingLanguage) -> &'static str {
    text(language, "Test and connect", "Проверить и подключить")
}

/// What the primary says while its check runs.
pub(crate) fn checking(language: MeetingLanguage) -> &'static str {
    text(language, "Checking…", "Проверяем…")
}

pub(crate) fn which_model(language: MeetingLanguage) -> &'static str {
    text(
        language,
        "Which model should answer?",
        "Какая модель будет отвечать?",
    )
}

/// What to choose by, for someone who knows none of the names.
pub(crate) fn choosing(
    models: usize,
    saved: bool,
    language: MeetingLanguage,
) -> Option<&'static str> {
    (models > 1 && !saved).then(|| {
        text(
            language,
            "Smaller models answer sooner and use less. You can change it later.",
            "Небольшие модели быстрее и экономнее. Выбор можно поменять позже.",
        )
    })
}

/// Why a page's next step waits for its first empty field.
pub(crate) fn address_first(language: MeetingLanguage) -> &'static str {
    text(language, "Enter the address first", "Сначала введите адрес")
}

pub(crate) fn key_first(language: MeetingLanguage) -> &'static str {
    text(language, "Enter the key first", "Сначала введите ключ")
}

pub(crate) fn model_first(language: MeetingLanguage) -> &'static str {
    text(language, "Enter the model first", "Сначала укажите модель")
}

/// Shows a list from its beginning.
pub(crate) fn to_top(list: &ScrollHandle) {
    list.set_offset(point(px(0.0), px(0.0)));
}

/// The headline over a list that came back empty.
pub(crate) fn no_models(language: MeetingLanguage) -> &'static str {
    text(
        language,
        "No models for this account",
        "Нет моделей для аккаунта",
    )
}

/// The headline while nobody can say that the connection still holds.
pub(crate) fn uncertain(language: MeetingLanguage) -> &'static str {
    text(language, "Check the connection", "Проверьте подключение")
}

pub(crate) fn keep_connection(language: MeetingLanguage) -> &'static str {
    text(language, "Keep it", "Оставить")
}

pub(crate) fn disconnecting(language: MeetingLanguage) -> &'static str {
    text(language, "Disconnecting…", "Отключаем…")
}

/// What is lost with the only connection.
pub(crate) fn without_answers(language: MeetingLanguage) -> &'static str {
    text(
        language,
        "Until you connect another AI, meetings only have a transcript.",
        "Пока вы не подключите другой ИИ, на встречах будет только транскрипт.",
    )
}

pub(crate) fn theme() -> freely_desktop::theme::Theme {
    crate::appearance::theme()
}

/// A key that is no longer used and could not be deleted. `again` once a
/// person tried it as well.
pub(crate) fn unused_key(again: bool, language: MeetingLanguage) -> &'static str {
    if again {
        text(
            language,
            "The unused key still couldn't be removed. Check that Keychain is unlocked, then try again.",
            "Неиспользуемый ключ по-прежнему не удалось удалить. Проверьте, что Связка ключей разблокирована, и повторите попытку.",
        )
    } else {
        text(
            language,
            "A key that Freely no longer uses is still in Keychain.",
            "В Связке ключей остался ключ, который Freely больше не использует.",
        )
    }
}

pub(crate) fn unused_key_removed(language: MeetingLanguage) -> &'static str {
    text(
        language,
        "The unused key was removed from Keychain.",
        "Неиспользуемый ключ удалён из Связки ключей.",
    )
}

/// What the name over a long list is for.
pub(crate) fn search_label(exact: bool, language: MeetingLanguage) -> &'static str {
    if exact {
        text(
            language,
            "Find a model or type its exact name",
            "Найти модель или ввести точное имя",
        )
    } else {
        text(language, "Find a model", "Найти модель")
    }
}

pub(crate) fn page_count(len: usize) -> usize {
    len.div_ceil(PAGE_SIZE).max(1)
}

pub(crate) fn page_label(page: usize, len: usize, language: MeetingLanguage) -> String {
    let (page, count) = (page + 1, page_count(len));
    match language {
        MeetingLanguage::English => format!("Page {page} of {count}"),
        MeetingLanguage::Russian => format!("Страница {page} из {count}"),
    }
}

/// The next step of the editor on screen, which Return takes. It is noted
/// while the page is drawn and only as long as the step can run.
#[derive(Default)]
pub(crate) struct ReturnStep(RefCell<Option<Choice>>);

impl ReturnStep {
    pub(crate) fn note(&self, choice: Option<Choice>) {
        self.0.replace(choice);
    }

    pub(crate) fn get(&self) -> Option<Choice> {
        self.0.borrow().clone()
    }
}

/// What draws an editor and hears its controls.
#[derive(Clone, Copy)]
pub(crate) struct Editor<'a> {
    pub(crate) language: MeetingLanguage,
    pub(crate) accessibility: Option<&'a Frame>,
    pub(crate) on_return: &'a ReturnStep,
    pub(crate) cx: &'a Context<'a, PanelView>,
}

/// The way back at the left of the water.
pub(crate) struct Back {
    pub(crate) id: &'static str,
    /// Where it leads, when it leaves the editor. An inner step says Back.
    pub(crate) leaves: Option<Origin>,
    pub(crate) disabled: bool,
    pub(crate) choice: Choice,
}

/// The one next step, at the right of the water.
pub(crate) struct Next {
    pub(crate) id: &'static str,
    pub(crate) label: &'static str,
    pub(crate) disabled: bool,
    pub(crate) choice: Choice,
}

/// A question that takes the page: what happens, and its two answers.
pub(crate) struct Question {
    pub(crate) title: SharedString,
    pub(crate) body: String,
    pub(crate) confirm: Next,
    /// The destructive answer is red. Others are the page's primary.
    pub(crate) destructive: bool,
    pub(crate) keep: (&'static str, &'static str, Choice),
    /// What the page says while the answer is carried out.
    pub(crate) working: Option<String>,
}

/// The models of one page of a catalog.
pub(crate) struct Models {
    pub(crate) id: &'static str,
    /// The first row's identifier ends with this page's first index.
    pub(crate) rows: Vec<Model>,
    pub(crate) disabled: bool,
}

pub(crate) struct Model {
    pub(crate) index: usize,
    pub(crate) name: String,
    pub(crate) detail: Option<SharedString>,
    pub(crate) selected: bool,
    pub(crate) choice: Choice,
}

/// The tone of an editor result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    Working,
    Note,
    Done,
    Attention,
    Failed,
}

/// Previous and next page controls around "Page 2 of 5", above the rows, so
/// they stay under the pointer. A control that has nowhere to go stays visible
/// and disabled.
pub(crate) struct Pager {
    pub page: usize,
    pub len: usize,
    pub previous: (&'static str, Choice),
    pub next: (&'static str, Choice),
    pub disabled: bool,
}

/// A step of an editor: its headline, what scrolls under it, and the water.
pub(crate) fn frame(headline: impl IntoElement, list: impl IntoElement, water: Water) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .tab_group()
        .on_key_down(crate::view::navigate_tab)
        .child(headline)
        .child(list)
        .child(water)
}

/// The content under a headline.
pub(crate) fn body() -> Div {
    div().gap(px(space::XL))
}

/// Fields right under a headline, which stand closer to it than rows do. The
/// smallest panel keeps that room for the first field.
pub(crate) fn form(fields: Div) -> Adaptive {
    page::adaptive(move |room, _| fields.when(!room.narrow(), |fields| fields.pt(px(space::M))))
}

/// Rows to choose from or to open. High contrast outlines them, so they stand
/// a little apart.
pub(crate) fn choices() -> Div {
    page::choices()
}

/// A part of a list that is seen whole or not at all. It reaches into the
/// gaps around it, over the hairline above or the margin below, but never
/// into the part next to it: the list would then leave out both.
pub(crate) fn entire(part: Div, above: f32, below: f32) -> Div {
    page::stack()
        .mt(px(-above))
        .mb(px(-below))
        .child(page::whole(
            page::stack().pt(px(above)).pb(px(below)).child(part),
        ))
}

/// Facts about money and data, one calm line each.
pub(crate) fn facts<'a>(facts: impl IntoIterator<Item = (Icon, &'a str)>) -> Div {
    page::stack()
        .gap(px(space::S))
        // A fact about money is not worth its first half.
        .children(facts.into_iter().map(|(glyph, copy)| {
            page::whole(
                div()
                    .flex()
                    .items_start()
                    .gap(px(space::M + 2.))
                    .child(
                        div().flex().flex_none().items_center().h(rems(1.25)).child(
                            icon_sized(glyph, rems(1.)).text_color(rgb(theme().palette.muted)),
                        ),
                    )
                    .child(page::sentence(copy.to_owned()).flex_1().min_w_0()),
            )
        }))
}

/// What to do elsewhere, in order.
pub(crate) fn steps(steps: [&'static str; 3]) -> Div {
    page::stack()
        .gap(px(space::M))
        .children(steps.into_iter().enumerate().map(|(index, copy)| {
            div()
                .flex()
                .items_start()
                .gap(px(space::M + 2.))
                .child(
                    div()
                        .flex_none()
                        .w(rems(1.))
                        .text_size(type_size::body())
                        .line_height(rems(1.25))
                        .text_color(rgb(theme().palette.muted))
                        .child(SharedString::from((index + 1).to_string())),
                )
                .child(
                    page::paragraph(copy, type_size::body(), rems(1.25), theme().palette.ink)
                        .flex_1()
                        .min_w_0(),
                )
        }))
}

impl Editor<'_> {
    pub(crate) fn tr(&self, english: &'static str, russian: &'static str) -> &'static str {
        text(self.language, english, russian)
    }

    /// Attaches the click and the accessibility marker to a control. The
    /// marker covers exactly the control's own hit area. A disabled control
    /// keeps its VoiceOver node, dimmed, with the same choice, so the node
    /// stays when the control is enabled again.
    pub(crate) fn wire(
        &self,
        control: Stateful<Div>,
        id: impl Into<SharedString>,
        name: impl Into<SharedString>,
        state: ControlState,
        disabled: bool,
        choice: Choice,
    ) -> Stateful<Div> {
        let (id, name) = (id.into(), name.into());
        let control = control
            .relative()
            .when_some(self.accessibility, |control, frame| {
                control.child(frame.choice_marker_with_state(
                    format!("freely-{id}"),
                    name.to_string(),
                    choice.clone(),
                    state.enabled(!disabled),
                ))
            });
        if disabled {
            return control;
        }
        control.on_click(self.cx.listener(move |view, press, _, _| {
            if meant(press) {
                let _ = view.send.send(choice.clone().message());
            }
        }))
    }

    pub(crate) fn back(&self, back: Back) -> Stateful<Div> {
        let label = self.tr("Back", "Назад");
        self.wire(
            page::way_back(back.id, label, back.disabled),
            back.id,
            back.leaves
                .map_or(label, |origin| origin.back_label(self.language)),
            ControlState::button(),
            back.disabled,
            back.choice,
        )
    }

    /// The water of a step. `working` is what a check is doing, beside the
    /// primary that started it, and `reason` is why the primary waits.
    pub(crate) fn water(
        &self,
        back: Back,
        next: Option<Next>,
        working: Option<(Target, &'static str, String)>,
        reason: Option<&'static str>,
    ) -> Water {
        let water = Water::default()
            .lead(Some(self.back(back)))
            .primary(next.map(|next| self.next(next, reason)));
        match (working, reason) {
            (Some((target, label, copy)), _) => {
                let marker = self.result(target, label, &copy);
                water.promise(copy, marker)
            }
            (None, Some(reason)) => water.reason(reason, None::<Div>),
            (None, None) => water,
        }
    }

    /// The page's one primary, in the water at the right. Return takes it
    /// too. One that waits says its `reason` to VoiceOver as well.
    fn next(&self, next: Next, reason: Option<&'static str>) -> Adaptive {
        self.on_return
            .note((!next.disabled).then(|| next.choice.clone()));
        self.large(next, Role::Primary, Fit::Primary, reason)
    }

    /// A second way on beside the primary.
    pub(crate) fn other(&self, other: Next) -> Adaptive {
        self.large(other, Role::Secondary, Fit::Secondary, None)
    }

    fn large(&self, next: Next, role: Role, fit: Fit, reason: Option<&'static str>) -> Adaptive {
        let button = kit::button(next.id, next.label)
            .role(role)
            .size(match fit {
                Fit::Secondary => Size::Regular,
                _ => Size::Large,
            })
            .disabled(next.disabled)
            .build(theme())
            // Room above and under a label that takes two lines.
            .py(px(space::XS));
        let button = match reason.filter(|_| next.disabled) {
            Some(reason) => button
                .relative()
                .when_some(self.accessibility, |button, frame| {
                    button.child(frame.waiting_choice_marker(
                        format!("freely-{}", next.id),
                        next.label.into(),
                        next.choice,
                        reason,
                    ))
                }),
            None => self.wire(
                button,
                next.id,
                next.label,
                ControlState::button(),
                next.disabled,
                next.choice,
            ),
        };
        page::snug(button, next.label, fit)
    }

    /// A button in a list, such as the fix for what a line says is wrong.
    pub(crate) fn button(
        &self,
        id: &'static str,
        label: &'static str,
        role: Role,
        glyph: Option<Icon>,
        disabled: bool,
        choice: Choice,
    ) -> Stateful<Div> {
        let mut control = kit::button(id, label)
            .role(role)
            .size(Size::Small)
            .disabled(disabled);
        if let Some(glyph) = glyph {
            control = control.icon(glyph);
        }
        self.wire(
            control.build(theme()).max_w_full(),
            id,
            label,
            ControlState::button(),
            disabled,
            choice,
        )
    }

    /// The row of a key that was entered and is not saved yet, in place of
    /// its field.
    pub(crate) fn held_key(
        &self,
        id: &'static str,
        label: &'static str,
        disabled: bool,
        change: Choice,
    ) -> Adaptive {
        self.labelled(
            label,
            div()
                .flex()
                .flex_wrap()
                .items_center()
                // As high as the field it stands for.
                .min_h(scaled_length(ENDPOINT_FIELD_HEIGHT))
                .gap(px(space::L))
                .child(page::sentence(
                    self.tr("Entered, not saved yet", "Введён, ещё не сохранён"),
                ))
                .child(self.button(
                    id,
                    self.tr("Use another key", "Ввести другой ключ"),
                    Role::Secondary,
                    None,
                    disabled,
                    change,
                )),
        )
    }

    /// The way to what a connection needs and this Mac does not have yet.
    pub(crate) fn get(&self, id: &'static str, label: &'static str, page: OfficialPage) -> Div {
        div().flex().child(page::whole(
            self.button(
                id,
                label,
                Role::Quiet,
                Some(Icon::External),
                false,
                Choice::OfficialPage(page),
            )
            .ml(rems(-0.625)),
        ))
    }

    /// One option of a list, as a full row with its mark.
    pub(crate) fn choice(
        &self,
        id: impl Into<SharedString>,
        title: impl Into<SharedString>,
        detail: Option<SharedString>,
        (mark, selected, disabled): (Mark, bool, bool),
        choice: Choice,
    ) -> Stateful<Div> {
        let (id, title) = (id.into(), title.into());
        // VoiceOver reads the detail too: it carries the saved state, the
        // account's address or the terms a check box accepts.
        let name = named(&title, detail.as_ref());
        self.wire(
            kit::choice_row(theme(), id.clone(), mark, selected, disabled)
                .child(page::row_text(title, detail))
                .child(page::row_bounds()),
            id,
            name,
            // VoiceOver reads the mark as a radio button or check box state.
            ControlState::mark(mark, selected),
            disabled,
            choice,
        )
    }

    /// A row that opens the next step.
    pub(crate) fn opens(
        &self,
        id: impl Into<SharedString>,
        title: impl Into<SharedString>,
        detail: Option<SharedString>,
        disabled: bool,
        choice: Choice,
    ) -> Stateful<Div> {
        let (id, title) = (id.into(), title.into());
        let name = named(&title, detail.as_ref());
        self.wire(
            page::opens(
                kit::choice_row(theme(), id.clone(), Mark::Disclosure, false, disabled)
                    .child(page::row_text(title, detail)),
            ),
            id,
            name,
            ControlState::button(),
            disabled,
            choice,
        )
    }

    /// A part of a saved connection: what it is, what it is set to, and the
    /// step that changes it. `value` may be a state instead of plain words.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn setting(
        &self,
        id: &'static str,
        glyph: Icon,
        title: &'static str,
        value: &str,
        state: Option<AnyElement>,
        disabled: bool,
        choice: Choice,
    ) -> Adaptive {
        self.named_setting(id, (glyph, title), value, state, false, disabled, choice)
    }

    /// The same over the fields of a form, whose values start where the
    /// fields do.
    pub(crate) fn form_setting(
        &self,
        id: &'static str,
        glyph: Icon,
        title: &'static str,
        value: &str,
        disabled: bool,
        choice: Choice,
    ) -> Adaptive {
        self.named_setting(id, (glyph, title), value, None, true, disabled, choice)
    }

    #[allow(clippy::too_many_arguments)]
    fn named_setting(
        &self,
        id: &'static str,
        (glyph, title): (Icon, &'static str),
        value: &str,
        state: Option<AnyElement>,
        in_form: bool,
        disabled: bool,
        choice: Choice,
    ) -> Adaptive {
        let muted = theme().palette.muted;
        let words = state.unwrap_or_else(|| {
            let value = SharedString::from(value.to_owned());
            page::stack()
                .text_color(rgb(muted))
                .child(page::lines(type_size::body(), move || {
                    div().child(value.clone())
                }))
                .into_any_element()
        });
        let row = self.wire(
            kit::choice_row(theme(), id, Mark::Disclosure, false, disabled).gap(px(space::L)),
            id,
            format!("{title}, {value}"),
            ControlState::button(),
            disabled,
            choice,
        );
        let glyph = icon_sized(glyph, rems(1.125))
            .flex_none()
            .text_color(rgb(muted));
        let title = page::row_title(title);
        page::adaptive(move |room, _| {
            let label = div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(space::L))
                .child(glyph)
                .child(title);
            let words = page::stack().min_w_0().whitespace_normal().child(words);
            let row = if room.wide() {
                let width = match in_form {
                    true => scaled_length(ENDPOINT_LABEL_WIDTH),
                    false => rems(10.),
                };
                // A field follows its label without the gap of a row.
                let words = words.when(in_form, |words| words.ml(px(-space::L)));
                row.child(label.w(width)).child(words.flex_1())
            } else {
                row.child(
                    page::stack()
                        .flex_1()
                        .min_w_0()
                        .child(label)
                        .child(words.pl(rems(1.125)).ml(px(space::L))),
                )
            };
            page::opens(row.min_h(rems(3.)))
        })
    }

    /// A part of a saved connection that is only told, with the control that
    /// belongs to it, if there is one.
    pub(crate) fn told(
        &self,
        glyph: Icon,
        title: &'static str,
        words: Div,
        end: Option<Stateful<Div>>,
    ) -> Adaptive {
        let glyph = icon_sized(glyph, rems(1.125))
            .flex_none()
            .text_color(rgb(theme().palette.muted));
        let title = page::row_title(title);
        page::adaptive(move |room, _| {
            let label = div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(space::L))
                .text_size(type_size::body())
                .child(glyph)
                .child(title);
            let end = end.map(page::whole);
            let row = div()
                .flex()
                .items_center()
                .min_h(rems(3.))
                .px(px(space::M + 2.))
                .py(px(space::S))
                .gap(px(space::L));
            let row = if room.wide() {
                row.child(label.w(rems(10.)))
                    .child(words.flex_1().min_w_0())
                    .children(end)
            } else {
                row.child(
                    page::stack().flex_1().min_w_0().child(label).child(
                        page::stack()
                            .items_start()
                            .gap(px(space::S))
                            .pl(rems(1.125))
                            .ml(px(space::L))
                            .child(words.w_full())
                            .children(end),
                    ),
                )
            };
            entire(row, 1., 0.)
        })
    }

    /// Rows of a saved connection, parted by hairlines.
    pub(crate) fn settings(&self, rows: Vec<Adaptive>) -> Div {
        let theme = theme();
        let mut list = page::rows();
        for (index, row) in rows.into_iter().enumerate() {
            // High contrast outlines each row instead.
            if index > 0 && !theme.contrast {
                list = list.child(page::hairline_over(1.5).px(px(page::ROW_REACH)));
            }
            list = list.child(row);
        }
        list
    }

    /// Removes the connection. It stands last, apart from what changes it.
    pub(crate) fn disconnect(&self, id: &'static str, disabled: bool, choice: Choice) -> Div {
        self.leave(id, self.tr("Disconnect…", "Отключить…"), disabled, choice)
    }

    /// The same under another name, where something else takes over.
    pub(crate) fn leave(
        &self,
        id: &'static str,
        label: &'static str,
        disabled: bool,
        choice: Choice,
    ) -> Div {
        div().flex().child(page::whole(
            self.button(id, label, Role::DestructiveQuiet, None, disabled, choice)
                .ml(rems(-0.625)),
        ))
    }

    /// One option of a group, such as a segment. VoiceOver reads it as a
    /// radio button with its state. While the group cannot change, every
    /// option stays readable, dimmed, and has no click.
    pub(crate) fn segment(
        &self,
        id: &'static str,
        label: &'static str,
        selected: bool,
        disabled: bool,
        choice: Choice,
    ) -> Stateful<Div> {
        self.wire(
            kit::segment_state(theme(), id, label, selected, disabled),
            id,
            label,
            ControlState::radio(selected),
            disabled,
            choice,
        )
    }

    /// A native text field with its label: at its left where there is room,
    /// and above it in a small panel or at large text sizes. `end` is a
    /// small control that belongs to the field.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn field(
        &self,
        fields: &ProviderFields,
        field: Field,
        id: &'static str,
        label: impl Into<SharedString>,
        end: Option<Div>,
        disabled: bool,
        choice: Choice,
    ) -> Adaptive {
        let label = label.into();
        let theme = theme();
        let palette = theme.palette;
        let focus = kit::focus_look(theme, None, palette.control_hover, palette.ink);
        let hover = palette.control_hover;
        let name = div()
            .id(id)
            .flex()
            .flex_none()
            .items_center()
            .h(scaled_length(26.))
            .px(px(space::S))
            .ml(px(-space::S))
            .rounded(px(radius::CONTROL))
            .text_size(type_size::body())
            .text_color(rgb(if disabled {
                palette.disabled
            } else {
                palette.muted
            }))
            .child(div().min_w_0().truncate().child(label.clone()))
            .when(!disabled, |name| {
                name.tab_index(0)
                    .cursor_pointer()
                    .hover(move |style| style.bg(rgb(hover)))
                    .focused(&focus)
            });
        let name = self.wire(
            name,
            id,
            label.clone(),
            ControlState::button(),
            disabled,
            choice.clone(),
        );
        let slot = fields.slot(field).when(!disabled, |slot| {
            // The native text answers for itself. This is the edge around it.
            slot.cursor_text().on_mouse_down(
                MouseButton::Left,
                self.cx.listener(move |view, _, _, _| {
                    let _ = view.send.send(choice.clone().message());
                }),
            )
        });
        beside_label((name, label), slot, end)
    }

    /// The same row for a choice that is not typed, such as how to sign in.
    pub(crate) fn labelled(&self, label: &'static str, control: Div) -> Adaptive {
        let name = div()
            .flex()
            .flex_none()
            .items_center()
            .h(scaled_length(26.))
            .text_size(type_size::body())
            .text_color(rgb(theme().palette.muted))
            .child(label);
        page::adaptive(move |room, _| {
            let row = if room.wide() {
                div()
                    .flex()
                    .items_center()
                    .child(name.w(scaled_length(ENDPOINT_LABEL_WIDTH)))
                    .child(control)
            } else {
                page::stack()
                    .items_start()
                    .gap(px(space::XXS))
                    .child(above_field(name))
                    .child(control)
            };
            entire(row, 0., MARGIN)
        })
    }

    /// Words that belong to the field above them, under its text.
    pub(crate) fn under_field(&self, words: Div) -> Adaptive {
        page::adaptive(move |room, _| {
            page::stack()
                .when(room.wide(), |line| {
                    line.pl(scaled_length(ENDPOINT_LABEL_WIDTH))
                })
                .child(words)
        })
    }

    /// Facts VoiceOver reads as one element.
    pub(crate) fn read(
        &self,
        words: Div,
        target: Target,
        label: &'static str,
        copy: String,
    ) -> Div {
        words
            .relative()
            .when_some(self.accessibility, |words, frame| {
                words.child(frame.marker(target, label.into(), Some(copy)))
            })
    }

    /// The marker of a result, for a line or for the words in the water.
    pub(crate) fn result(
        &self,
        target: Target,
        label: &'static str,
        copy: &str,
    ) -> Option<impl IntoElement> {
        self.accessibility
            .map(|frame| frame.marker(target, label.into(), Some(copy.to_owned())))
    }

    /// An editor result next to what it is about, with the control that
    /// settles it. Work in progress is said in the water instead.
    pub(crate) fn status(
        &self,
        (target, label): (Target, &'static str),
        outcome: Outcome,
        copy: String,
        fix: Option<AnyElement>,
    ) -> Div {
        let marker = self.result(target, label, &copy);
        let tone = match outcome {
            Outcome::Working => {
                return page::working(label, copy).relative().children(marker);
            }
            Outcome::Note => Tone::Neutral,
            Outcome::Done => Tone::Success,
            Outcome::Attention => Tone::Warning,
            Outcome::Failed => Tone::Danger,
        };
        // The lines stand close, so the last one needs its own margin.
        let last_line = || {
            div()
                .absolute()
                .left_0()
                .right_0()
                .bottom(px(-MARGIN))
                .child(page::whole(
                    div().pb(px(MARGIN)).child(div().h(rems(1.125))),
                ))
        };
        page::stack()
            .relative()
            .child(page::adaptive(move |room, _| {
                if room.wide() {
                    return page::trouble(tone, copy, fix).relative().child(last_line());
                }
                page::stack()
                    .gap(px(space::S))
                    .child(
                        page::trouble(tone, copy, None)
                            .relative()
                            .child(last_line()),
                    )
                    .children(fix.map(|fix| div().flex().child(page::whole(fix))))
            }))
            .children(marker)
    }

    /// The rows of one catalog page. Long names wrap, so a model is never
    /// told apart by letters that are cut off.
    pub(crate) fn models(&self, models: Models) -> Div {
        choices().children(models.rows.into_iter().map(|model| {
            self.choice(
                format!("{}-{}", models.id, model.index),
                model.name,
                model.detail,
                (Mark::Radio, model.selected, models.disabled),
                model.choice,
            )
        }))
    }

    /// Tries once more to delete a key that nothing uses. It asks nothing:
    /// Freely was deleting this key when it failed.
    pub(crate) fn remove_unused_key(&self, id: &'static str, choice: Choice) -> Stateful<Div> {
        self.button(
            id,
            self.tr("Remove unused key", "Удалить ненужный ключ"),
            Role::Secondary,
            None,
            false,
            choice,
        )
    }

    /// The name over a list that is too long to read, which narrows it down.
    /// `exact` where the service takes a name that it does not list.
    pub(crate) fn search(
        &self,
        fields: &ProviderFields,
        shelf: &Shelf,
        models: usize,
        exact: bool,
        disabled: bool,
    ) -> Option<Adaptive> {
        shelf.needs_search(models).then(|| {
            self.field(
                fields,
                Field::Model,
                "find-model",
                search_label(exact, self.language),
                None,
                disabled,
                Choice::FindModel,
            )
        })
    }

    /// Said instead of rows when no name fits what was typed.
    pub(crate) fn nothing_found(&self, found: usize) -> Option<Div> {
        (found == 0).then(|| {
            page::sentence(self.tr(
                "No model in this list has that name.",
                "Модели с таким именем в списке нет.",
            ))
        })
    }

    pub(crate) fn pager(&self, pager: Pager) -> Option<Div> {
        let count = page_count(pager.len);
        if count < 2 {
            return None;
        }
        let theme = theme();
        // VoiceOver hears where each arrow leads from, as the label shows.
        let where_now = page_label(pager.page, pager.len, self.language);
        let step =
            |(id, choice): (&'static str, Choice), glyph, label: &'static str, blocked: bool| {
                let disabled = pager.disabled || blocked;
                self.wire(
                    kit::icon_button(id, glyph)
                        .role(Role::Quiet)
                        .size(Size::Small)
                        .disabled(disabled)
                        .build(theme)
                        .tooltip(kit::tooltip(theme, label)),
                    id,
                    format!("{label} · {where_now}"),
                    ControlState::button(),
                    disabled,
                    choice,
                )
            };
        let bar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(space::S))
            .ml(rems(-0.375))
            .child(step(
                pager.previous,
                Icon::ChevronLeft,
                self.tr("Previous page", "Предыдущая страница"),
                pager.page == 0,
            ))
            .child(
                div()
                    .text_size(type_size::body())
                    .text_color(rgb(theme.palette.muted))
                    .child(where_now.clone()),
            )
            .child(step(
                pager.next,
                Icon::ChevronRight,
                self.tr("Next page", "Следующая страница"),
                pager.page + 1 >= count,
            ));
        Some(div().flex().child(page::whole(bar)))
    }

    /// A question as a page of its own, so its answer is never next to a
    /// control that means something else. VoiceOver reads the question
    /// before its two answers.
    pub(crate) fn question(&self, question: Question) -> Div {
        let Question {
            title,
            body,
            confirm,
            destructive,
            keep: (keep_id, keep_label, keep_choice),
            working,
        } = question;
        let busy = working.is_some();
        let marker = self.accessibility.map(|frame| {
            frame.marker(
                Target::EditorQuestion,
                title.to_string(),
                Some(format!("{title} {body}")),
            )
        });
        let role = if destructive {
            Role::Destructive
        } else {
            Role::Primary
        };
        let water = Water::default()
            .other(Some(self.other(Next {
                id: keep_id,
                label: keep_label,
                disabled: busy,
                choice: keep_choice,
            })))
            .primary(Some(self.large(
                Next {
                    disabled: busy || confirm.disabled,
                    ..confirm
                },
                role,
                Fit::Primary,
                None,
            )));
        frame(
            page::headline(title).marker(marker),
            page::list(
                "editor-question",
                self::body()
                    .child(page::paragraph(
                        body,
                        type_size::body(),
                        rems(1.375),
                        theme().palette.ink,
                    ))
                    .children(working.map(|copy| page::working("editor-question-working", copy))),
            ),
            water,
        )
    }
}

/// VoiceOver's name for a row: its title, and its detail after a comma.
fn named(title: &SharedString, detail: Option<&SharedString>) -> SharedString {
    match detail {
        Some(detail) => format!("{title}, {detail}").into(),
        None => title.clone(),
    }
}

/// A label over its field stands close to it.
fn above_field<E: Styled>(name: E) -> E {
    name.max_w_full().h(scaled_length(20.))
}

/// The label column grows with the text, so what fits in it always does.
pub(super) fn fits_label_column(label: &str) -> bool {
    text_width(label, DEFAULT_REM) <= ENDPOINT_LABEL_WIDTH - space::M
}

/// A field beside its label, or under one that is too long for its column.
fn beside_label(
    (name, label): (Stateful<Div>, SharedString),
    slot: Div,
    end: Option<Div>,
) -> Adaptive {
    let fits = fits_label_column(&label);
    page::adaptive(move |room, _| {
        let row = if room.wide() && fits {
            div()
                .flex()
                .items_center()
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .w(scaled_length(ENDPOINT_LABEL_WIDTH))
                        .pr(px(space::M))
                        .child(name.max_w_full()),
                )
                .child(slot.flex_1().min_w_0())
                .children(end.map(|end| end.flex_none().pl(px(space::M))))
        } else {
            page::stack()
                .gap(px(space::XXS))
                .child(div().flex().child(above_field(name)))
                .child(slot)
                .children(end.map(|end| end.pt(px(space::S))))
        };
        entire(row, 0., MARGIN)
    })
}

/// The name of a group of rows.
pub(crate) fn heading(label: impl Into<SharedString>) -> Div {
    let label = label.into();
    page::stack().child(page::lines(type_size::body(), move || {
        div()
            .font_weight(freely_desktop::theme::weight::NAME)
            .text_color(rgb(theme().palette.ink))
            .child(label.clone())
    }))
}
