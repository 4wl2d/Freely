//! What the pages of an AI connection add to the [parts](Ui) of every page
//! of setup: where a check says how it went, a catalog of models, and a
//! question that takes the page.
use super::super::accessibility::{Choice, Target};
use super::super::view::page::{self, Screen};
use super::super::view::setup::parts::{Kind, Next, Press, Ui};
use super::super::view::Style;
use super::finder::Finder;
use freely_desktop::icons::Icon;
use freely_desktop::kit::{self, Mark, Role, Size};
use freely_desktop::theme::{space, text, Tone};
use gpui::{div, prelude::*, px, rems, rgb, Div, SharedString, Stateful};
use std::ops::Deref;

/// Models on one page of a catalog.
pub(in crate::windows_app) const PAGE_SIZE: usize = 12;

/// What draws an editor and hears its controls.
#[derive(Clone, Copy)]
pub(in crate::windows_app) struct Editor<'a> {
    pub(in crate::windows_app) ui: Ui<'a>,
    /// The status that announces what a check does and how it ended.
    pub(in crate::windows_app) result: Target,
}

impl<'a> Deref for Editor<'a> {
    type Target = Ui<'a>;

    fn deref(&self) -> &Self::Target {
        &self.ui
    }
}

/// A question that takes the page: what happens, and its two answers.
pub(in crate::windows_app) struct Question {
    pub(in crate::windows_app) id: &'static str,
    pub(in crate::windows_app) title: SharedString,
    pub(in crate::windows_app) body: String,
    pub(in crate::windows_app) confirm: Next,
    pub(in crate::windows_app) keep: (&'static str, &'static str, Choice),
    /// What the page says while the answer is carried out.
    pub(in crate::windows_app) working: Option<&'static str>,
}

/// One model of a catalog.
pub(in crate::windows_app) struct Model {
    pub(in crate::windows_app) index: usize,
    pub(in crate::windows_app) name: String,
    pub(in crate::windows_app) detail: Option<SharedString>,
    pub(in crate::windows_app) selected: bool,
    pub(in crate::windows_app) choice: Choice,
}

/// Previous and next page controls around "Page 2 of 5". A control that has
/// nowhere to go stays visible and disabled.
pub(in crate::windows_app) struct Pager {
    pub(in crate::windows_app) page: usize,
    pub(in crate::windows_app) len: usize,
    pub(in crate::windows_app) previous: (&'static str, Choice),
    pub(in crate::windows_app) next: (&'static str, Choice),
    pub(in crate::windows_app) disabled: bool,
}

fn page_count(len: usize) -> usize {
    len.div_ceil(PAGE_SIZE).max(1)
}

fn page_label(page: usize, len: usize, russian: bool) -> String {
    let (page, count) = (page + 1, page_count(len));
    if russian {
        format!("Страница {page} из {count}")
    } else {
        format!("Page {page} of {count}")
    }
}

/// The step that runs the test and, once it passes, puts the model to use.
pub(in crate::windows_app) fn use_model(style: Style) -> &'static str {
    style.t("Use this model", "Использовать модель")
}

/// What the primary says while its check runs.
pub(in crate::windows_app) fn checking(style: Style) -> &'static str {
    style.t("Checking…", "Проверяем…")
}

pub(in crate::windows_app) fn which_model(style: Style) -> &'static str {
    style.t("Which model should answer?", "Какая модель будет отвечать?")
}

/// Why the primary of a list of models waits.
pub(in crate::windows_app) fn choose_a_model(style: Style) -> &'static str {
    style.t("Choose a model", "Выберите модель")
}

/// The headline over a list that came back empty.
pub(in crate::windows_app) fn no_models(style: Style) -> &'static str {
    style.t("No models for this account", "Нет моделей для аккаунта")
}

/// The headline while nobody can say that the connection still holds.
pub(in crate::windows_app) fn uncertain(style: Style) -> &'static str {
    style.t("Check the connection", "Проверьте подключение")
}

pub(in crate::windows_app) fn keep_connection(style: Style) -> &'static str {
    style.t("Keep it", "Оставить")
}

pub(in crate::windows_app) fn disconnecting(style: Style) -> &'static str {
    style.t("Disconnecting…", "Отключаем…")
}

/// What a check of a model asks, in words for the page that runs it.
pub(in crate::windows_app) fn asking_a_test(style: Style) -> &'static str {
    style.t(
        "Asking a short test question…",
        "Задаём короткий пробный вопрос…",
    )
}

/// What to choose by, for someone who knows none of the names.
pub(in crate::windows_app) fn choosing(
    models: usize,
    saved: bool,
    style: Style,
) -> Option<&'static str> {
    (models > 1 && !saved).then(|| {
        style.t(
            "Smaller models answer sooner and use less. You can change it later.",
            "Небольшие модели быстрее и экономнее. Выбор можно поменять позже.",
        )
    })
}

/// What is lost with the only connection.
pub(in crate::windows_app) fn without_answers(style: Style) -> &'static str {
    style.t(
        "Until you connect another AI, meetings only have a transcript.",
        "Пока вы не подключите другой ИИ, на встречах будет только транскрипт.",
    )
}

/// The content under a headline.
pub(in crate::windows_app) fn body() -> Div {
    page::stack().gap(px(space::L))
}

/// Rows to choose from or to open. High contrast outlines them, so they
/// stand a little apart.
pub(in crate::windows_app) fn choices() -> Div {
    page::choices()
}

/// What to do elsewhere, in order.
pub(in crate::windows_app) fn steps(style: Style, steps: [&'static str; 3]) -> Div {
    let p = style.theme.palette;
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
                        .text_size(text::body())
                        .line_height(rems(1.25))
                        .text_color(rgb(p.muted))
                        .child(SharedString::from((index + 1).to_string())),
                )
                .child(
                    page::paragraph(copy, text::body(), rems(1.25), p.ink)
                        .flex_1()
                        .min_w_0(),
                )
        }))
}

impl Editor<'_> {
    /// The words beside the primary: what a check is doing.
    pub(in crate::windows_app) fn working(
        &self,
        screen: Screen,
        copy: Option<impl Into<String>>,
    ) -> Screen {
        let Some(copy) = copy.map(Into::<String>::into) else {
            return screen;
        };
        let marker = self.announces(self.result, &copy);
        screen.promise(copy, marker)
    }

    /// A result that the page says in its own words.
    pub(in crate::windows_app) fn told_result(&self, words: Div, copy: &str) -> Div {
        words.relative().children(self.announces(self.result, copy))
    }

    /// Removes the connection. It stands last, apart from what changes it.
    pub(in crate::windows_app) fn disconnect(
        &self,
        id: &'static str,
        name: String,
        press: Press,
    ) -> Div {
        let label = self.tr("Disconnect…", "Отключить…");
        self.leave(id, label, name, press)
    }

    /// A result beside what it is about, with the control that settles it.
    pub(in crate::windows_app) fn status(
        &self,
        tone: Tone,
        copy: impl Into<String>,
        fix: Option<Stateful<Div>>,
    ) -> Div {
        self.announced(self.result, tone, copy, fix)
    }

    /// Work in progress where its result will stand.
    pub(in crate::windows_app) fn asking(&self, id: &'static str, copy: &str) -> Div {
        self.told_result(page::working(id, copy.to_owned()), copy)
    }

    /// The rows of one catalog page. Long names wrap, so a model is never
    /// told apart by letters that are cut off.
    pub(in crate::windows_app) fn models(
        &self,
        id: &'static str,
        rows: Vec<Model>,
        disabled: bool,
    ) -> Div {
        choices().children(rows.into_iter().map(|model| {
            self.option(
                SharedString::from(format!("{id}-{}", model.index)),
                model.name,
                model.detail,
                None,
                (Mark::Radio, model.selected),
                model.choice.held(disabled),
            )
        }))
    }

    /// The name over a list that is too long to read, which narrows it down.
    /// `exact` where the service takes a name that it does not list.
    pub(in crate::windows_app) fn search(
        &self,
        id: &'static str,
        finder: &Finder,
        exact: bool,
        held: bool,
    ) -> Option<Div> {
        let label = if exact {
            self.tr(
                "Find a model or type its exact name",
                "Найти модель или ввести точное имя",
            )
        } else {
            self.tr("Find a model", "Найти модель")
        };
        let field = finder.field.as_ref()?;
        Some(self.searches(id, label, field, held))
    }

    /// Said instead of rows when no name fits what was typed.
    pub(in crate::windows_app) fn nothing_found(&self, found: usize) -> Option<Div> {
        (found == 0).then(|| {
            self.sentence(self.tr(
                "No model in this list has that name.",
                "Модели с таким именем в списке нет.",
            ))
        })
    }

    pub(in crate::windows_app) fn pager(&self, pager: Pager) -> Option<Div> {
        let count = page_count(pager.len);
        if count < 2 {
            return None;
        }
        let theme = self.style.theme;
        // UI Automation reads where each arrow leads from, as the label shows.
        let where_now = page_label(pager.page, pager.len, self.style.russian());
        let step =
            |(id, choice): (&'static str, Choice), glyph, label: &'static str, blocked: bool| {
                let press = choice.held(pager.disabled || blocked);
                self.wire(
                    kit::icon_button(id, glyph)
                        .role(Role::Quiet)
                        .size(Size::Small)
                        .disabled(press.is_held())
                        .build(theme)
                        .tooltip(kit::tooltip(theme, label)),
                    format!("{label} · {where_now}"),
                    Kind::Button,
                    press,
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
                    .text_size(text::body())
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
    /// control that means something else. UI Automation reads the question
    /// before its two answers.
    pub(in crate::windows_app) fn question(&self, question: Question) -> Screen {
        let Question {
            id,
            title,
            body: words,
            confirm,
            keep: (keep_id, keep_label, keep_choice),
            working,
        } = question;
        let busy = working.is_some();
        let marker = self.says(&title);
        let text = self.read(
            page::paragraph(
                words.clone(),
                text::body(),
                rems(1.375),
                self.style.theme.palette.ink,
            ),
            words,
        );
        let body = body()
            .child(text)
            .children(working.map(|copy| self.asking("editor-question-working", copy)));
        let label = confirm.label;
        let answer = page::primary(confirm.id, label).role(Role::Destructive);
        let screen = Screen::new(id, title, body).named(marker);
        self.other(
            screen,
            Next {
                id: keep_id,
                label: keep_label,
                press: keep_choice.held(busy),
            },
        )
        .primary(
            label,
            self.large(
                answer,
                Next {
                    press: confirm.press.held(busy),
                    ..confirm
                },
            ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_of_models_ends_with_the_catalog() {
        assert_eq!(page_count(0), 1);
        assert_eq!(page_count(PAGE_SIZE), 1);
        assert_eq!(page_count(PAGE_SIZE + 1), 2);
        assert_eq!(page_label(1, 25, false), "Page 2 of 3");
        assert_eq!(page_label(0, 3, true), "Страница 1 из 1");
    }
}
