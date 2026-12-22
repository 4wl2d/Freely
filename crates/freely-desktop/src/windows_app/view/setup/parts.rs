//! What the pages of setup and of every connection are made of: rows to
//! choose from, a saved setting that opens its own step, a labelled field,
//! and a problem beside what it is about. Every control runs the [`Press`]
//! it was drawn with, for the pointer, the keyboard and UI Automation alike.
use super::super::page::{self, Adaptive, Screen, WayBack, MARGIN};
use super::super::Style;
use crate::windows_app::accessibility::{invoke_setup, Choice, Disclosure, Frame, Target};
use crate::windows_app::audio_choices::Action as AudioChoice;
use crate::windows_app::chatgpt_settings::Step as ChatGptStep;
use crate::windows_app::speech_setup::Step as CloudStep;
use crate::windows_app::text_field::TextField;
use crate::windows_app::SetupWindow;
use freely_desktop::icons::{icon_sized, Icon};
use freely_desktop::kit::{self, Mark, Role, Size};
use freely_desktop::official_page::OfficialPage;
use freely_desktop::prose::prose;
use freely_desktop::theme::{radius, space, text, weight, Theme, Tone};
use gpui::{
    div, prelude::*, px, rems, rgb, AnyElement, ClickEvent, Context, Div, ElementId, Entity,
    Focusable, KeyDownEvent, Length, SharedString, Stateful, Window,
};

/// The width of a field's label where it stands beside the field, in rems.
const LABEL: f32 = 8.5;
/// The width of a setting's name, in rems.
const NAME: f32 = 11.;

/// What a control does, and whether it may do it now. A held control stays
/// in sight, dimmed, and its node says that it is not available.
#[derive(Clone)]
pub(in crate::windows_app) struct Press {
    does: Does,
    held: bool,
}

#[derive(Clone)]
enum Does {
    Fixed(Target),
    Choice(Choice),
}

impl From<Target> for Press {
    fn from(target: Target) -> Self {
        Self {
            does: Does::Fixed(target),
            held: false,
        }
    }
}

impl From<Choice> for Press {
    fn from(choice: Choice) -> Self {
        Self {
            does: Does::Choice(choice),
            held: false,
        }
    }
}

impl From<AudioChoice> for Press {
    fn from(choice: AudioChoice) -> Self {
        Choice::Audio(choice).into()
    }
}

impl From<CloudStep> for Press {
    fn from(step: CloudStep) -> Self {
        AudioChoice::Cloud(step).into()
    }
}

impl Choice {
    pub(in crate::windows_app) fn held(self, held: bool) -> Press {
        Press::from(self).held(held)
    }
}

impl Press {
    pub(in crate::windows_app) fn held(self, held: bool) -> Self {
        Self {
            held: self.held || held,
            ..self
        }
    }

    pub(in crate::windows_app) fn is_held(&self) -> bool {
        self.held
    }

    fn run(&self, view: &mut SetupWindow, window: &mut Window, cx: &mut Context<SetupWindow>) {
        match &self.does {
            Does::Fixed(target) => invoke_setup(*target, view, window, cx),
            Does::Choice(choice) => choice.clone().invoke(view, window, cx),
        }
    }
}

/// What a control is to UI Automation.
#[derive(Clone, Copy)]
pub(in crate::windows_app) enum Kind {
    Button,
    /// One of several, and whether it is chosen.
    Row(Mark, bool),
    /// It opens and closes a list under it.
    Opens(Disclosure, bool),
}

/// The page's next step, at the right of the water.
pub(in crate::windows_app) struct Next {
    pub(in crate::windows_app) id: &'static str,
    pub(in crate::windows_app) label: &'static str,
    pub(in crate::windows_app) press: Press,
}

impl Next {
    /// The step for Enter, while it can run.
    fn enter(
        &self,
    ) -> Option<impl Fn(&mut SetupWindow, &mut Window, &mut Context<SetupWindow>) + 'static> {
        let press = self.press.clone();
        // Enter never allows the use of a plan.
        let allows = matches!(
            press.does,
            Does::Choice(Choice::ChatGpt(ChatGptStep::AllowPlan(_)))
        );
        (!press.held && !allows).then_some(
            move |view: &mut SetupWindow, window: &mut Window, cx: &mut Context<SetupWindow>| {
                press.run(view, window, cx)
            },
        )
    }
}

/// What draws a page and hears its controls.
#[derive(Clone, Copy)]
pub(in crate::windows_app) struct Ui<'a> {
    pub(in crate::windows_app) style: Style,
    pub(in crate::windows_app) frame: Option<&'a Frame>,
    pub(in crate::windows_app) cx: &'a Context<'a, SetupWindow>,
}

/// A part of a list that is seen whole or not at all. It reaches into the
/// gaps around it, but never into the part next to it.
fn entire(part: Div, above: f32, below: f32) -> Div {
    page::stack()
        .mt(px(-above))
        .mb(px(-below))
        .child(page::whole(
            page::stack().pt(px(above)).pb(px(below)).child(part),
        ))
}

/// Words under a list of rows, in line with the rows' marks.
pub(in crate::windows_app) fn inset(copy: Div) -> Div {
    copy.mx(px(page::ROW_REACH)).my(px(space::XS))
}

/// The words of a row that can be focused: its name and, under it, what
/// that is set to, in `muted`. The focus style replaces all text styles of
/// the row, so the words bring their own size.
pub(in crate::windows_app) fn row_text(
    title: impl Into<SharedString>,
    detail: Option<SharedString>,
    muted: u32,
) -> Div {
    let detail = detail.map(|detail| {
        page::lines(text::caption(), move || {
            div()
                .min_w_0()
                .text_size(text::caption())
                .text_color(rgb(muted))
                .child(prose(detail.clone()))
        })
    });
    page::row_text(title, None)
        .text_size(text::body())
        .children(detail)
}

/// The colour of a row's icon and of what it says after its name. Where a
/// `held` row cannot fade as a whole, they fade with the name.
pub(in crate::windows_app) fn beside_name(theme: Theme, held: bool) -> u32 {
    if held && !theme.fades() {
        theme.faint(theme.palette.disabled)
    } else {
        theme.palette.muted
    }
}

/// A row's name: its title, then what its second line says.
pub(in crate::windows_app) fn named(title: &str, detail: Option<&SharedString>) -> String {
    match detail {
        Some(detail) => format!("{title} · {detail}"),
        None => title.to_owned(),
    }
}

/// A label over its field stands close to it.
fn above_field<E: Styled>(name: E) -> E {
    name.max_w_full().h(rems(1.25))
}

impl Ui<'_> {
    pub(in crate::windows_app) fn tr(
        &self,
        english: &'static str,
        russian: &'static str,
    ) -> &'static str {
        self.style.t(english, russian)
    }

    /// Attaches the press and the UI Automation node to a control. The node
    /// covers exactly the control's own hit area. A page of setup takes only
    /// the first press of a double click, so the second one does not answer
    /// the page that came after it.
    pub(in crate::windows_app) fn wire(
        &self,
        control: Stateful<Div>,
        name: impl Into<String>,
        kind: Kind,
        press: impl Into<Press>,
    ) -> Stateful<Div> {
        let press = press.into();
        let control = control.relative().when_some(self.frame, |control, frame| {
            let name = name.into();
            control.child(match (&press.does, kind) {
                (Does::Fixed(target), _) if press.held => {
                    frame.disabled_marker(*target, name).into_any_element()
                }
                (Does::Fixed(target), Kind::Button) => {
                    frame.marker(*target, name, None).into_any_element()
                }
                (Does::Fixed(target), Kind::Row(mark, selected)) => frame
                    .row_marker(*target, name, mark, selected)
                    .into_any_element(),
                (Does::Fixed(target), Kind::Opens(list, open)) => frame
                    .disclosure_marker(*target, name, list, open)
                    .into_any_element(),
                (Does::Choice(choice), _) if press.held => frame
                    .disabled_choice_marker(name, choice.clone())
                    .into_any_element(),
                (Does::Choice(choice), Kind::Row(mark, selected)) => frame
                    .choice_row_marker(name, choice.clone(), mark, selected)
                    .into_any_element(),
                (Does::Choice(choice), Kind::Button | Kind::Opens(..)) => frame
                    .choice_marker(name, Some(choice.clone()))
                    .into_any_element(),
            })
        });
        if press.held {
            return control;
        }
        control.on_click(
            self.cx
                .listener(move |view, click: &ClickEvent, window, cx| {
                    if click.click_count() < 2
                        && view.actions.is_none()
                        && view.settings_accepts_control(window)
                    {
                        press.run(view, window, cx);
                    }
                }),
        )
    }

    /// The marker of words that UI Automation reads.
    pub(in crate::windows_app) fn says(&self, copy: &str) -> Option<impl IntoElement + use<>> {
        self.frame
            .map(|frame| frame.choice_marker(copy.to_owned(), None))
    }

    /// The marker of a status that is announced when it changes.
    pub(in crate::windows_app) fn announces(
        &self,
        target: Target,
        copy: &str,
    ) -> Option<impl IntoElement + use<>> {
        self.frame
            .map(|frame| frame.marker(target, copy.to_owned(), None))
    }

    /// Words that UI Automation reads as one element.
    pub(in crate::windows_app) fn read(&self, words: Div, copy: impl AsRef<str>) -> Div {
        words.relative().children(self.says(copy.as_ref()))
    }

    /// One plain sentence.
    pub(in crate::windows_app) fn sentence(&self, copy: impl Into<SharedString>) -> Div {
        let copy = copy.into();
        self.read(page::sentence(copy.clone()), copy)
    }

    /// The page's name, which UI Automation reads first.
    pub(in crate::windows_app) fn screen(
        &self,
        id: &'static str,
        headline: impl Into<SharedString>,
        body: Div,
    ) -> Screen {
        let headline = headline.into();
        let marker = self.says(&headline);
        Screen::new(id, headline, body).named(marker)
    }

    /// The way back at the left of the water.
    pub(in crate::windows_app) fn way_back(
        &self,
        id: &'static str,
        label: &'static str,
        press: impl Into<Press>,
    ) -> WayBack {
        let press = press.into();
        page::way_back(id, label, press.held, |back| {
            self.wire(back, label, Kind::Button, press.clone())
        })
    }

    /// The page's one primary.
    pub(in crate::windows_app) fn primary(&self, screen: Screen, next: Next) -> Screen {
        let name = next.label.to_owned();
        self.primary_named(screen, next, name)
    }

    /// The same with a longer name, such as the model it is for.
    pub(in crate::windows_app) fn primary_named(
        &self,
        screen: Screen,
        next: Next,
        name: String,
    ) -> Screen {
        let (label, enter) = (next.label, next.enter());
        let button = page::primary(next.id, label);
        screen
            .primary(label, self.large_named(button, next, name))
            .enter(enter)
    }

    /// The primary that goes on to the next page.
    pub(in crate::windows_app) fn forward(&self, screen: Screen, next: Next) -> Screen {
        let (label, enter) = (next.label, next.enter());
        screen
            .forward(label, self.large(page::primary(next.id, label), next))
            .enter(enter)
    }

    /// A second way on beside the primary.
    pub(in crate::windows_app) fn other(&self, screen: Screen, next: Next) -> Screen {
        let label = next.label;
        screen.other(label, self.large(page::secondary(next.id, label), next))
    }

    pub(in crate::windows_app) fn large(&self, button: kit::Button, next: Next) -> Stateful<Div> {
        let name = next.label.to_owned();
        self.large_named(button, next, name)
    }

    fn large_named(&self, button: kit::Button, next: Next, name: String) -> Stateful<Div> {
        let button = button.disabled(next.press.held).build(self.style.theme);
        self.wire(button, name, Kind::Button, next.press)
    }

    /// The words beside a primary that cannot run: why it waits.
    pub(in crate::windows_app) fn waits(
        &self,
        screen: Screen,
        reason: Option<&'static str>,
    ) -> Screen {
        match reason {
            Some(reason) => screen.reason(reason, self.says(reason)),
            None => screen,
        }
    }

    /// A small button of a list, such as the fix for what a line says is
    /// wrong. A long label wraps at large text instead of leaving the panel.
    pub(in crate::windows_app) fn button(
        &self,
        id: &'static str,
        label: &'static str,
        role: Role,
        glyph: Option<Icon>,
        press: impl Into<Press>,
    ) -> Stateful<Div> {
        self.button_named(id, label, label.to_owned(), role, glyph, press)
    }

    /// The same with a longer name, such as whose account it is about.
    pub(in crate::windows_app) fn button_named(
        &self,
        id: &'static str,
        label: &'static str,
        name: String,
        role: Role,
        glyph: Option<Icon>,
        press: impl Into<Press>,
    ) -> Stateful<Div> {
        let press = press.into();
        let mut button = kit::button(id, label)
            .role(role)
            .size(Size::Small)
            .disabled(press.held);
        if let Some(glyph) = glyph {
            button = button.icon(glyph);
        }
        self.wire(
            button.build(self.style.theme).max_w_full(),
            name,
            Kind::Button,
            press,
        )
    }

    /// The way to what a connection needs and this PC does not have yet. Its
    /// words start where those around it do.
    pub(in crate::windows_app) fn get(
        &self,
        id: &'static str,
        label: &'static str,
        page: OfficialPage,
    ) -> Div {
        let button = self.button(
            id,
            label,
            Role::Quiet,
            Some(Icon::External),
            Choice::OfficialPage(page),
        );
        div()
            .flex()
            .child(page::whole(button.ml(self.outdent(10.))))
    }

    /// The quiet button of a chosen row that leads to another choice.
    pub(in crate::windows_app) fn change(
        &self,
        id: &'static str,
        label: &'static str,
        press: impl Into<Press>,
    ) -> Stateful<Div> {
        self.wire(
            kit::button(id, label)
                .role(Role::Quiet)
                .size(Size::Small)
                .trailing(Icon::ChevronRight)
                .build(self.style.theme),
            label,
            Kind::Button,
            press,
        )
    }

    /// A row that shows or hides more of a list in place. Its arrow stands
    /// where the other rows have their mark.
    pub(in crate::windows_app) fn unfolds(
        &self,
        id: &'static str,
        title: impl Into<SharedString>,
        name: impl Into<String>,
        open: bool,
        kind: Kind,
        press: impl Into<Press>,
    ) -> Stateful<Div> {
        let theme = self.style.theme;
        let arrow = match open {
            true => Icon::ChevronUp,
            false => Icon::ChevronDown,
        };
        self.wire(
            kit::choice_row(theme, id, Mark::Disclosure, false, false)
                .child(in_place_of_mark(arrow, theme.palette.muted))
                .child(row_text(title, None, theme.palette.muted))
                .child(page::row_bounds()),
            name,
            kind,
            press,
        )
    }

    /// A row with its mark, which stands beside the name of a `tall` one.
    fn marked(
        &self,
        id: impl Into<ElementId>,
        (mark, selected): (Mark, bool),
        held: bool,
        tall: bool,
    ) -> Stateful<Div> {
        let theme = self.style.theme;
        match tall {
            true => kit::tall_choice_row(theme, id, mark, selected, held),
            false => kit::choice_row(theme, id, mark, selected, held),
        }
    }

    /// One option of a list, as a full row with its mark. `more` stands
    /// under its words, such as how the chosen model's download is going, with
    /// whether it shows anything now.
    /// UI Automation reads the detail too: it carries the address of an
    /// account or the terms a check box accepts.
    pub(in crate::windows_app) fn option(
        &self,
        id: impl Into<ElementId>,
        title: impl Into<SharedString>,
        detail: Option<SharedString>,
        more: Option<(Div, bool)>,
        (mark, selected): (Mark, bool),
        press: impl Into<Press>,
    ) -> Stateful<Div> {
        let (title, press) = (title.into(), press.into());
        let (more, tall) = more.unzip();
        let tall = tall == Some(true);
        let name = named(&title, detail.as_ref());
        let muted = beside_name(self.style.theme, press.held);
        let row = self.marked(id, (mark, selected), press.held, tall);
        // The row is read before what stands under its words.
        self.wire(row, name, Kind::Row(mark, selected), press)
            .child(row_text(title, detail, muted).children(more))
            .child(page::row_bounds())
    }

    /// An option with a button of its own, such as the way to change what it
    /// stands for.
    pub(in crate::windows_app) fn changeable(
        &self,
        id: impl Into<ElementId>,
        title: impl Into<SharedString>,
        detail: Option<SharedString>,
        change: Option<Stateful<Div>>,
        selected: bool,
        press: impl Into<Press>,
    ) -> Stateful<Div> {
        let (title, press) = (title.into(), press.into());
        let name = named(&title, detail.as_ref());
        let muted = beside_name(self.style.theme, press.held);
        let row = self.marked(id, (Mark::Radio, selected), press.held, false);
        self.wire(row, name, Kind::Row(Mark::Radio, selected), press)
            // The button lies on the row, and pressing it does not choose it.
            .child(page::chosen_words(
                row_text(title, detail, muted),
                change.map(|change| change.occlude()),
            ))
            .child(page::row_bounds())
    }

    /// A row that opens the next step.
    pub(in crate::windows_app) fn opens(
        &self,
        id: impl Into<ElementId>,
        glyph: Option<Icon>,
        title: impl Into<SharedString>,
        detail: Option<SharedString>,
        press: impl Into<Press>,
    ) -> Stateful<Div> {
        let (title, press) = (title.into(), press.into());
        let name = named(&title, detail.as_ref());
        let theme = self.style.theme;
        let muted = beside_name(theme, press.held);
        self.wire(
            leads_on(
                kit::choice_row(theme, id, Mark::Disclosure, false, press.held)
                    .children(glyph.map(|glyph| in_place_of_mark(glyph, muted)))
                    .child(row_text(title, detail, muted)),
                muted,
            ),
            name,
            Kind::Button,
            press,
        )
    }

    /// One of the places where speech can become text, which opens its own
    /// page. `chosen` marks the one in use.
    pub(in crate::windows_app) fn place(
        &self,
        id: &'static str,
        title: &'static str,
        detail: impl Into<SharedString>,
        chosen: bool,
        press: impl Into<Press>,
    ) -> Stateful<Div> {
        let detail = detail.into();
        let name = named(title, Some(&detail));
        let theme = self.style.theme;
        let words = row_text(title, Some(detail), theme.palette.muted);
        self.wire(
            page::opens(
                kit::choice_row(theme, id, Mark::Radio, chosen, false)
                    .child(page::row_words(words)),
            ),
            name,
            Kind::Row(Mark::Radio, chosen),
            press,
        )
    }

    /// The choice in use as a row that is not a control itself. `change`
    /// inside it is the way to another one. A `tall` one says more than its
    /// name and detail.
    pub(in crate::windows_app) fn chosen(
        &self,
        id: &'static str,
        words: Div,
        spoken: &str,
        change: Option<Stateful<Div>>,
        tall: bool,
    ) -> Stateful<Div> {
        // The mark says it to the eye only.
        let spoken = format!("{spoken} · {}", self.tr("Selected", "Выбрано"));
        self.marked(id, (Mark::Radio, true), false, tall)
            .cursor_default()
            .tab_stop(false)
            .relative()
            .children(self.says(&spoken))
            .child(page::chosen_words(words, change))
            .child(page::row_bounds())
    }

    /// One option of a small group, such as a language.
    pub(in crate::windows_app) fn segment(
        &self,
        id: &'static str,
        label: &'static str,
        name: impl Into<String>,
        selected: bool,
        press: impl Into<Press>,
    ) -> Stateful<Div> {
        let press = press.into();
        self.wire(
            kit::segment_state(self.style.theme, id, label, selected, press.held),
            name,
            Kind::Row(Mark::Radio, selected),
            press,
        )
    }

    /// A part of a saved connection: what it is, what it is set to, and the
    /// step that changes it. `state` may stand in place of the plain words.
    pub(in crate::windows_app) fn setting(
        &self,
        id: &'static str,
        glyph: Icon,
        title: &'static str,
        value: &str,
        state: Option<AnyElement>,
        press: impl Into<Press>,
    ) -> Adaptive {
        self.named_setting(id, (glyph, title), value, state, false, press.into())
    }

    /// The same over the fields of a form, whose values start where the
    /// fields do.
    pub(in crate::windows_app) fn form_setting(
        &self,
        id: &'static str,
        glyph: Icon,
        title: &'static str,
        value: &str,
        press: impl Into<Press>,
    ) -> Adaptive {
        self.named_setting(id, (glyph, title), value, None, true, press.into())
    }

    fn named_setting(
        &self,
        id: &'static str,
        (glyph, title): (Icon, &'static str),
        value: &str,
        state: Option<AnyElement>,
        in_form: bool,
        press: Press,
    ) -> Adaptive {
        let theme = self.style.theme;
        let muted = beside_name(theme, press.held);
        let words = state.unwrap_or_else(|| plain_value(value, muted).into_any_element());
        let row = self.wire(
            kit::choice_row(theme, id, Mark::Disclosure, false, press.held).gap(px(space::L)),
            format!("{title} · {value}"),
            Kind::Button,
            press,
        );
        let label = setting_name(glyph, title, muted);
        page::adaptive(move |room, _| {
            let words = page::stack().min_w_0().whitespace_normal().child(words);
            let row = if room.wide() {
                let width = if in_form { LABEL } else { NAME };
                // A field follows its label without the gap of a row.
                let words = words.when(in_form, |words| words.ml(px(-space::L)));
                row.child(label.w(rems(width))).child(words.flex_1())
            } else {
                row.child(
                    page::stack()
                        .flex_1()
                        .min_w_0()
                        .child(label)
                        .child(under_name(words)),
                )
            };
            leads_on(row.min_h(rems(3.)), muted)
        })
    }

    /// A part of a connection that is only told, with the control that
    /// belongs to it, if there is one.
    pub(in crate::windows_app) fn told(
        &self,
        glyph: Icon,
        title: &'static str,
        words: Div,
        end: Option<Stateful<Div>>,
    ) -> Adaptive {
        let label = setting_name(glyph, title, self.style.theme.palette.muted);
        page::adaptive(move |room, _| {
            let end = end.map(page::whole);
            let row = div()
                .flex()
                .items_center()
                .min_h(rems(3.))
                .px(px(page::ROW_REACH))
                .py(px(space::S))
                .gap(px(space::L))
                .text_size(text::body());
            let row = if room.wide() {
                row.child(label.w(rems(NAME)))
                    .child(words.flex_1().min_w_0())
                    .children(end)
            } else {
                row.child(
                    page::stack().flex_1().min_w_0().child(label).child(
                        under_name(page::stack())
                            .items_start()
                            .gap(px(space::S))
                            .child(words.w_full())
                            .children(end),
                    ),
                )
            };
            entire(row, 1., 0.)
        })
    }

    /// The same for plain words.
    pub(in crate::windows_app) fn told_value(
        &self,
        glyph: Icon,
        title: &'static str,
        value: &str,
    ) -> Adaptive {
        let words = plain_value(value, self.style.theme.palette.muted);
        let words = self.read(words, format!("{title} · {value}"));
        self.told(glyph, title, words, None)
    }

    /// Rows of a saved connection, parted by hairlines.
    pub(in crate::windows_app) fn settings(&self, rows: Vec<Adaptive>) -> Div {
        let theme = self.style.theme;
        let mut list = page::rows().when(theme.contrast, |list| list.gap(px(space::S)));
        for (index, row) in rows.into_iter().enumerate() {
            // High contrast outlines each row instead.
            if index > 0 && !theme.contrast {
                list = list.child(page::hairline_over(1.5).px(px(page::ROW_REACH)));
            }
            list = list.child(row);
        }
        list
    }

    /// A text field with its label: at its left where there is room, and
    /// above it in a small window or at large text sizes. Its name leads
    /// into the field; `holds` is what UI Automation reads after it, never
    /// a key.
    pub(in crate::windows_app) fn field(
        &self,
        id: &'static str,
        label: &'static str,
        holds: Option<&str>,
        input: &Entity<TextField>,
        leads: impl Into<Press>,
    ) -> Adaptive {
        let theme = self.style.theme;
        let name = match holds.filter(|holds| !holds.is_empty()) {
            Some(holds) => format!("{label} · {holds}"),
            None => label.to_owned(),
        };
        let label = self
            .label(label)
            .id(id)
            .rounded(px(radius::CONTROL))
            .cursor_pointer();
        let slot = page::stack()
            .text_size(text::body())
            .line_height(rems(1.25))
            .text_color(rgb(theme.palette.ink))
            .child(input.clone());
        beside_label(self.wire(label, name, Kind::Button, leads), slot)
    }

    /// The field over a long list, under its name: that says too much to
    /// share a line with it. It only shows its text while it is `held`.
    pub(in crate::windows_app) fn searches(
        &self,
        id: &'static str,
        label: &'static str,
        input: &Entity<TextField>,
        held: bool,
    ) -> Div {
        let p = self.style.theme.palette;
        let typed = input.read(self.cx).value();
        let words = (!typed.is_empty()).then(|| typed.to_owned().into());
        let name = div()
            .id(id)
            .min_w_0()
            .rounded(px(radius::CONTROL))
            .text_size(text::body())
            .line_height(rems(1.25))
            .text_color(rgb(p.muted))
            .child(label)
            .when(!held, |name| name.cursor_pointer());
        let press = Press::from(self.to(input)).held(held);
        let name = self.wire(name, named(label, words.as_ref()), Kind::Button, press);
        let field = page::stack()
            .text_size(text::body())
            .line_height(rems(1.25));
        let field = if held {
            field.child(held_text(typed.to_owned(), p.muted))
        } else {
            field.text_color(rgb(p.ink)).child(input.clone())
        };
        entire(
            page::stack()
                .gap(px(space::XS))
                .child(div().flex().child(name))
                .child(field),
            0.,
            MARGIN,
        )
    }

    /// Goes to a text field by its name.
    pub(in crate::windows_app) fn to(&self, input: &Entity<TextField>) -> Choice {
        Choice::Focus(input.focus_handle(self.cx).downgrade())
    }

    /// The same row while a check runs: it only shows what the check was
    /// started with. UI Automation reads that value, never a key.
    pub(in crate::windows_app) fn locked(&self, label: &'static str, held: String) -> Adaptive {
        let name = self
            .label(label)
            .relative()
            .children(self.says(&format!("{label} · {held}")));
        let slot = page::stack().child(held_text(held, self.style.theme.palette.muted));
        beside_label(name, slot)
    }

    /// What stands in a key field's place while the key that a failed check
    /// took out of it is still here.
    pub(in crate::windows_app) fn held_key(
        &self,
        id: &'static str,
        change: impl Into<Press>,
    ) -> Div {
        div()
            .flex()
            .flex_wrap()
            .items_center()
            // As high as the field it stands for.
            .min_h(rems(1.875))
            .gap(px(space::L))
            .child(self.sentence(self.tr("Entered, not saved yet", "Введён, ещё не сохранён")))
            .child(self.button(
                id,
                self.tr("Use another key", "Ввести другой ключ"),
                Role::Secondary,
                None,
                change,
            ))
    }

    /// The same row for a choice that is not typed, such as how to sign in.
    pub(in crate::windows_app) fn labelled(&self, label: &'static str, control: Div) -> Adaptive {
        beside_label(self.label(label), page::stack().child(control))
    }

    fn label(&self, label: &'static str) -> Div {
        div()
            .flex()
            .flex_none()
            .items_center()
            .h(rems(1.875))
            .text_size(text::body())
            .text_color(rgb(self.style.theme.palette.muted))
            .child(div().min_w_0().truncate().child(label))
    }

    /// Return in one of `fields` presses the page's next step, unless that
    /// waits for something.
    pub(in crate::windows_app) fn on_return(
        &self,
        body: Div,
        fields: &[&Entity<TextField>],
        next: impl Into<Press>,
    ) -> Div {
        let next = next.into();
        if next.held {
            return body;
        }
        let fields: Vec<_> = fields
            .iter()
            .map(|field| field.focus_handle(self.cx))
            .collect();
        body.on_key_down(
            self.cx
                .listener(move |view, event: &KeyDownEvent, window, cx| {
                    let key = &event.keystroke;
                    if key.key == "enter"
                        && !event.is_held
                        && !key.modifiers.modified()
                        && fields.iter().any(|field| field.is_focused(window))
                        && view.actions.is_none()
                        && view.settings_accepts_control(window)
                    {
                        cx.stop_propagation();
                        next.run(view, window, cx);
                    }
                }),
        )
    }

    /// A problem where it happened, with the control that settles it, which
    /// stands under the words when the line is short.
    pub(in crate::windows_app) fn trouble(
        &self,
        tone: Tone,
        copy: impl Into<String>,
        fix: Option<Stateful<Div>>,
    ) -> Div {
        let copy = copy.into();
        let marker = self.says(&copy);
        problem(tone, copy, fix, marker)
    }

    /// The same as the page's own status.
    pub(in crate::windows_app) fn announced(
        &self,
        target: Target,
        tone: Tone,
        copy: impl Into<String>,
        fix: Option<Stateful<Div>>,
    ) -> Div {
        let copy = copy.into();
        let marker = self.announces(target, &copy);
        problem(tone, copy, fix, marker)
    }

    /// The margin of a quiet button that reaches out for its words to start
    /// with the text above, in points at 100% text. Under system colours its
    /// outline would leave a window with large text, so there it stays with
    /// those of the rows.
    pub(in crate::windows_app) fn outdent(&self, points: f32) -> Length {
        match self.style.theme.system_colors {
            true => px(-points).into(),
            false => rems(-points / 16.).into(),
        }
    }

    /// Leaves a connection. It stands last, apart from what changes it.
    pub(in crate::windows_app) fn leave(
        &self,
        id: &'static str,
        label: &'static str,
        name: String,
        press: impl Into<Press>,
    ) -> Div {
        div().flex().child(page::whole(
            self.button_named(id, label, name, Role::DestructiveQuiet, None, press)
                .ml(self.outdent(10.)),
        ))
    }
}

/// A problem with its fix at the end of the line, or under the words when
/// the line is short.
fn problem(
    tone: Tone,
    copy: String,
    fix: Option<Stateful<Div>>,
    marker: Option<impl IntoElement>,
) -> Div {
    let fix = fix.map(IntoElement::into_any_element);
    page::stack()
        .relative()
        .child(page::adaptive(move |room, _| {
            if room.wide() {
                return page::trouble(tone, copy, fix);
            }
            page::stack()
                .gap(px(space::S))
                .child(page::trouble(tone, copy, None))
                .children(fix.map(|fix| div().flex().child(page::whole(fix))))
        }))
        .children(marker)
}

/// What a field held when a check began.
fn held_text(held: String, muted: u32) -> Div {
    div()
        .flex()
        .items_center()
        .min_h(rems(1.875))
        .text_size(text::body())
        .line_height(rems(1.25))
        .text_color(rgb(muted))
        .child(div().min_w_0().child(SharedString::from(held)))
}

/// As [`page::opens`], with an arrow that fades with the row's other parts.
fn leads_on(row: Stateful<Div>, muted: u32) -> Stateful<Div> {
    row.child(
        icon_sized(Icon::ChevronRight, rems(1.))
            .flex_none()
            .text_color(rgb(muted)),
    )
    .relative()
    .child(page::row_bounds())
}

/// An icon as wide as the mark of a row, so that the words after it start
/// where those of the rows with a mark do.
fn in_place_of_mark(glyph: Icon, muted: u32) -> impl IntoElement {
    icon_sized(glyph, rems(1.))
        .flex_none()
        .text_color(rgb(muted))
}

/// The name of a setting with its icon.
fn setting_name(glyph: Icon, title: &'static str, muted: u32) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(space::L))
        // Kept through the row's focus style, as in `row_text`.
        .text_size(text::body())
        .child(
            icon_sized(glyph, rems(1.125))
                .flex_none()
                .text_color(rgb(muted)),
        )
        .child(page::row_title(title))
}

/// What stands under such a name starts where the name does.
fn under_name(words: Div) -> Div {
    words.pl(rems(1.125)).ml(px(space::L))
}

fn plain_value(value: &str, muted: u32) -> Div {
    page::paragraph(value.to_owned(), text::body(), rems(1.25), muted)
}

/// A name and what belongs to it, on one line where there is room.
fn beside_label(name: impl IntoElement + Styled + 'static, slot: Div) -> Adaptive {
    page::adaptive(move |room, _| {
        let row = if room.wide() {
            div()
                .flex()
                .items_center()
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .w(rems(LABEL))
                        .pr(px(space::M))
                        .child(name.max_w_full()),
                )
                .child(slot.flex_1().min_w_0())
        } else {
            page::stack()
                .gap(px(space::XXS))
                .child(div().flex().child(above_field(name)))
                .child(slot)
        };
        entire(row, 0., MARGIN)
    })
}

/// Words that belong to the field above them, under its text.
pub(in crate::windows_app) fn under_field(words: Div) -> Adaptive {
    page::adaptive(move |room, _| {
        page::stack()
            .when(room.wide(), |line| line.pl(rems(LABEL)))
            .child(words)
    })
}

/// The name of a group of rows.
pub(in crate::windows_app) fn group_name(
    style: Style,
    label: impl Into<SharedString>,
) -> impl IntoElement {
    let (label, ink) = (label.into(), style.theme.palette.ink);
    page::heading(page::stack().child(page::lines(text::body(), move || {
        div()
            .font_weight(weight::NAME)
            .text_color(rgb(ink))
            .child(label.clone())
    })))
}

/// Facts about money and data, one calm line each.
pub(in crate::windows_app) fn facts(
    style: Style,
    facts: impl IntoIterator<Item = (Icon, String)>,
) -> Div {
    let muted = style.theme.palette.muted;
    page::stack()
        .gap(px(space::S))
        // A fact about money is not worth its first half.
        .children(facts.into_iter().map(|(glyph, copy)| {
            page::whole(page::beside(
                icon_sized(glyph, rems(1.)).text_color(rgb(muted)),
                page::sentence(copy),
            ))
        }))
}

/// A small heading over one card, as the Settings window groups its rows.
pub(in crate::windows_app) fn group(
    style: Style,
    heading: impl Into<SharedString>,
    end: Option<Stateful<Div>>,
) -> Div {
    let theme = style.theme;
    page::stack()
        .flex_none()
        .gap(px(space::M))
        .child(page::heading(
            div()
                .flex()
                .items_center()
                .gap(px(space::M))
                .child(kit::heading(theme, heading).flex_1().min_w_0())
                .children(end),
        ))
}

/// The card of a group. `rows` reach its edges as the window's others do.
pub(in crate::windows_app) fn card(style: Style, rows: Div) -> Div {
    kit::pane(style.theme)
        .flex()
        .flex_col()
        .flex_none()
        .px(px(radius::CARD - radius::CONTROL))
        .py(px(radius::CARD - radius::CONTROL))
        .child(rows)
}
