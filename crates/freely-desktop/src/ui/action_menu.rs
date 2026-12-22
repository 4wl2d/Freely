//! A transient menu. Search edits never enter a meeting draft or the saved panel snapshot.
mod row;
mod view;

pub use row::{Group, Row};

use gpui::{px, Pixels, ScrollHandle};
use unicode_segmentation::UnicodeSegmentation;
use uuid::Uuid;

const QUERY_BYTES: usize = 128;
/// Words that find a command both before and during a meeting.
const SUGGESTED_SEARCHES: (&str, &str) = (
    "Try “audio”, “screen”, “answer” or “settings”.",
    "Попробуйте «звук», «экран», «ответ» или «настройки».",
);

#[derive(Clone, Debug)]
pub enum Input {
    Toggle,
    Dismiss,
    Previous,
    Next,
    Backspace,
    Type(String),
    Enter,
    Click(Uuid, usize),
}

pub struct Menu<T> {
    id: Uuid,
    rows: Vec<Row<T>>,
    matches: Vec<usize>,
    selected: usize,
    query: String,
    russian: bool,
    scroll: ScrollHandle,
    /// An unavailable row the user tried to run. Its reason stays visible
    /// until the next key or click.
    explained: Option<usize>,
    /// The row whose question shows. Pressing it again runs it; anything
    /// else takes the question back.
    asking: Option<usize>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Effect<T> {
    Stay,
    Close,
    Invoke(T),
}

impl<T: Copy> Menu<T> {
    pub fn new(mut rows: Vec<Row<T>>, russian: bool) -> Self {
        // Ending a meeting is a separate final section. Keep all other
        // groups and their keyboard order intact.
        rows.sort_by_key(|row| row.group == Some(Group::End));
        let mut menu = Self {
            id: Uuid::new_v4(),
            selected: 0,
            query: String::new(),
            matches: Vec::with_capacity(rows.len()),
            rows,
            russian,
            scroll: ScrollHandle::new(),
            explained: None,
            asking: None,
        };
        menu.filter();
        menu
    }

    /// Replace the rows after the state behind them changed, keeping the
    /// search and the selected command. Retained clicks and accessibility
    /// presses for the old rows stop matching because the menu id changes.
    pub fn refresh(&mut self, rows: Vec<Row<T>>)
    where
        T: PartialEq,
    {
        let mut next = Self::new(rows, self.russian);
        if next.rows.len() == self.rows.len()
            && next.rows.iter().zip(&self.rows).all(|(a, b)| a.same(b))
        {
            return;
        }
        let selected = self
            .matches
            .get(self.selected)
            .map(|&index| self.rows[index].name);
        let explained = self.explained.map(|index| self.rows[index].name);
        next.query = std::mem::take(&mut self.query);
        next.scroll = self.scroll.clone();
        next.filter();
        if let Some(position) = selected.and_then(|name| {
            next.matches
                .iter()
                .position(|&index| next.rows[index].name == name)
        }) {
            next.selected = position;
        }
        // The reason the user asked for stays while its command is still
        // unavailable, even as other rows change around it.
        next.explained = explained.and_then(|name| {
            next.matches
                .iter()
                .copied()
                .find(|&index| next.rows[index].name == name && next.rows[index].action.is_none())
        });
        // A question stands only for the very thing it was asked about: an
        // answer that arrives meanwhile must not be cleared in its place.
        next.asking = self.asking.and_then(|index| {
            let asked = &self.rows[index];
            next.matches.iter().copied().find(|&index| {
                let row = &next.rows[index];
                row.name == asked.name && row.action == asked.action && row.confirm.is_some()
            })
        });
        *self = next;
    }

    fn label(&self, (en, ru): (&'static str, &'static str)) -> &'static str {
        if self.russian {
            ru
        } else {
            en
        }
    }

    fn filter(&mut self) {
        let query = self.query.to_lowercase();
        let category = Group::search(query.trim());
        // Unavailable commands stay visible, dimmed, with the reason they
        // cannot run. Enter on one explains the reason instead of running.
        self.matches.clear();
        self.matches
            .extend(self.rows.iter().enumerate().filter_map(|(i, row)| {
                let in_category = category.is_some() && row.group == category;
                (in_category || row.matches(&query)).then_some(i)
            }));
        // Prefer enabled commands in the requested section, then direct
        // matches from other sections. Keep a command whose name starts
        // with the query ahead of its section's other rows.
        if let Some(category) = category {
            self.matches.sort_by_cached_key(|&index| {
                let row = &self.rows[index];
                if row.group != Some(category) {
                    return 3;
                }
                if row.action.is_none() {
                    return 2;
                }
                let starts_with_query = [row.name.0, row.name.1]
                    .iter()
                    .any(|label| label.to_lowercase().starts_with(query.trim()));
                u8::from(!starts_with_query)
            });
        }
        // A full command name takes precedence over matches assembled from
        // aliases. For example, "Pause meeting audio" must target one source
        // even though "Pause meeting" also has the search keyword "audio".
        let exact = query.trim().trim_end_matches('…');
        if !exact.is_empty() {
            if let Some(position) = self.matches.iter().position(|&index| {
                let (en, ru) = self.rows[index].name;
                [en, ru]
                    .iter()
                    .any(|label| label.trim_end_matches('…').to_lowercase() == exact)
            }) {
                self.matches[..=position].rotate_right(1);
            }
        }
        // Without a search, start on the first command that can run so
        // Enter never begins on an explanation.
        self.selected = if query.trim().is_empty() {
            self.matches
                .iter()
                .position(|&index| self.rows[index].action.is_some())
                .unwrap_or(0)
        } else {
            0
        };
    }

    // Headers live inside the first matching item's layout. They never take a
    // scroll index, accept clicks or become a keyboard selection of their own.
    fn heading(&self, position: usize) -> Option<&'static str> {
        let group = self.rows[*self.matches.get(position)?].group?;
        if group == Group::End
            || (position > 0 && self.rows[self.matches[position - 1]].group == Some(group))
        {
            return None;
        }
        Some(self.label(group.title()))
    }

    /// End meeting stands alone below a divider instead of a heading.
    fn divider(&self, position: usize) -> bool {
        let is_end = |position: usize| {
            self.matches
                .get(position)
                .is_some_and(|&index| self.rows[index].group == Some(Group::End))
        };
        position > 0 && is_end(position) && !is_end(position - 1)
    }

    pub fn input(&mut self, input: Input) -> Effect<T> {
        let count = self.matches.len();
        self.explained = None;
        let asked = self.asking.take();
        match input {
            // Escape takes back the question before it closes the menu.
            Input::Dismiss if asked.is_some() => return Effect::Stay,
            Input::Toggle | Input::Dismiss => return Effect::Close,
            Input::Previous if count > 0 => self.selected = (self.selected + count - 1) % count,
            Input::Next if count > 0 => self.selected = (self.selected + 1) % count,
            Input::Type(text) => {
                let previous = self.query.len();
                for character in text.graphemes(true) {
                    if character.chars().any(char::is_control) {
                        continue;
                    }
                    if character.len() > QUERY_BYTES - self.query.len() {
                        break;
                    }
                    self.query.push_str(character);
                }
                if previous == self.query.len() {
                    return Effect::Stay;
                }
                self.filter();
            }
            Input::Backspace => {
                let Some((start, _)) = self.query.grapheme_indices(true).next_back() else {
                    return Effect::Stay;
                };
                self.query.truncate(start);
                self.filter();
            }
            Input::Enter if count > 0 => return self.run(self.matches[self.selected], asked),
            Input::Click(id, index) if id == self.id && self.matches.contains(&index) => {
                if let Some(position) = self.matches.iter().position(|&row| row == index) {
                    self.selected = position;
                }
                return self.run(index, asked);
            }
            _ => return Effect::Stay,
        }
        self.reveal_selected();
        Effect::Stay
    }

    /// Scrolls the selected row into view, as far from the sheet's edges as
    /// its fill stands from the sheet's sides.
    fn reveal_selected(&self) {
        let Some(row) = self.scroll.bounds_for_item(self.selected) else {
            // Not laid out yet; the list scrolls when it is.
            self.scroll.scroll_to_item(self.selected);
            return;
        };
        let view = self.scroll.bounds();
        let mut offset = self.scroll.offset();
        offset.y = revealed(
            offset.y,
            (view.top(), view.bottom()),
            (row.top(), row.bottom()),
            px(view::ROW_MARGIN),
        );
        self.scroll.set_offset(offset);
    }

    fn run(&mut self, index: usize, asked: Option<usize>) -> Effect<T> {
        let row = &self.rows[index];
        match row.action {
            Some(_) if row.confirm.is_some() && asked != Some(index) => {
                self.asking = Some(index);
                Effect::Stay
            }
            Some(action) => Effect::Invoke(action),
            None => {
                self.explained = Some(index);
                Effect::Stay
            }
        }
    }

    /// What a row is called now: its command, or its question once asked.
    fn title(&self, index: usize) -> &'static str {
        let row = &self.rows[index];
        self.label(match row.confirm.filter(|_| self.asking == Some(index)) {
            Some(confirm) => confirm.question,
            None => row.name,
        })
    }

    /// The verb on the button of a row that is asking.
    fn verb(&self, index: usize) -> Option<&'static str> {
        let confirm = self.rows[index].confirm?;
        (self.asking == Some(index)).then(|| self.label(confirm.verb))
    }

    /// Why a listed command cannot run now, or `None` when it can.
    pub fn row_reason(&self, index: usize) -> Option<&'static str> {
        let row = self.rows.get(index)?;
        row.action.is_none().then(|| self.label(row.reason))
    }

    /// The words at the end of a row: why it cannot run now, or what it
    /// changes.
    pub fn row_aside(&self, index: usize) -> Option<&'static str> {
        let detail = self.rows.get(index)?.detail;
        self.row_reason(index)
            .or_else(|| detail.map(|detail| self.label(detail)))
    }

    /// The typed search, without the placeholder.
    pub fn query(&self) -> &str {
        &self.query
    }

    /// The native accessibility bridge uses each original command's stable
    /// identifier. A press still goes through the menu identity and filter.
    pub fn row_action(&self, index: usize) -> Option<T> {
        self.rows.get(index)?.action
    }

    pub fn filter_text(&self) -> String {
        if self.query.is_empty() {
            self.placeholder(false).into()
        } else {
            self.query.clone()
        }
    }

    /// What the empty search row says, in one word on a `narrow` sheet.
    fn placeholder(&self, narrow: bool) -> &'static str {
        self.label(if narrow {
            ("Search", "Поиск")
        } else {
            ("Search actions", "Поиск действий")
        })
    }

    /// What the list says when nothing matches: the words that were typed,
    /// then some that do find commands.
    fn nothing_found(&self) -> (String, &'static str) {
        let query = self.query.trim();
        let found = if self.russian {
            format!("По запросу «{query}» ничего нет")
        } else {
            format!("Nothing matches “{query}”")
        };
        (found, self.label(SUGGESTED_SEARCHES))
    }

    pub fn selection_text(&self) -> String {
        match self.matches.get(self.selected) {
            Some(&i) => {
                let mut value = format!(
                    "{} · {} / {}",
                    self.title(i),
                    self.selected + 1,
                    self.matches.len()
                );
                let said = if self.asking == Some(i) {
                    self.row_aside(i)
                } else {
                    self.row_reason(i)
                };
                if let Some(said) = said {
                    value.push_str(" · ");
                    value.push_str(said);
                }
                value
            }
            None => self
                .label(("No matching actions", "Ничего не найдено"))
                .into(),
        }
    }
}

/// The scroll offset nearest to `offset` that shows the whole row with
/// `room` around it. A row too tall for the view shows its top.
fn revealed(offset: Pixels, view: (Pixels, Pixels), row: (Pixels, Pixels), room: Pixels) -> Pixels {
    let top = view.0 - row.0 + room;
    let bottom = view.1 - row.1 - room;
    offset.min(bottom).max(top)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::answer_actions::{AnswerAction, DETAIL_REASON};

    #[test]
    fn the_arrows_scroll_no_further_than_the_selected_row_needs() {
        let view = (px(100.), px(300.));
        let scroll = |offset: f32, top: f32, bottom: f32| {
            f32::from(revealed(px(offset), view, (px(top), px(bottom)), px(6.)))
        };
        // Already in view: nothing moves.
        assert_eq!(scroll(0., 106., 136.), 0.);
        assert_eq!(scroll(-50., 200., 230.), -50.);
        // Below the edge, then above it.
        assert_eq!(scroll(0., 290., 320.), -26.);
        assert_eq!(scroll(-200., 200., 230.), -94.);
        // The first row returns to the very top.
        assert_eq!(scroll(-200., 106., 136.), 0.);
        // Taller than the view: its top wins.
        assert_eq!(scroll(0., 200., 500.), -94.);
    }

    fn actions() -> Menu<u8> {
        Menu::new(
            vec![
                Row::new("Pause microphone", "Пауза микрофона", "mute", 1),
                Row::new("Pause meeting audio", "Пауза звука", "mute", 2),
            ],
            true,
        )
    }

    #[test]
    fn ignored_edits_preserve_the_action_that_enter_will_invoke() {
        let mut menu = actions();
        menu.input(Input::Next);
        menu.input(Input::Backspace);
        assert_eq!(menu.input(Input::Enter), Effect::Invoke(2));
        menu.input(Input::Type("\n".into()));
        assert_eq!(menu.input(Input::Enter), Effect::Invoke(2));
    }

    #[test]
    fn backspace_removes_one_visible_character_and_restores_matching_rows() {
        let mut menu = actions();
        menu.input(Input::Type("микр👨‍💻".into()));
        assert_eq!(menu.input(Input::Enter), Effect::Stay);
        menu.input(Input::Backspace);
        assert_eq!(menu.filter_text(), "микр");
        assert_eq!(menu.input(Input::Enter), Effect::Invoke(1));
    }

    #[test]
    fn filtering_and_navigation_use_only_visible_rows() {
        let mut menu = actions();
        menu.input(Input::Previous);
        assert_eq!(menu.input(Input::Enter), Effect::Invoke(2));
        menu.input(Input::Type("mute МИКР".into()));
        menu.input(Input::Next);
        assert_eq!(menu.input(Input::Enter), Effect::Invoke(1));
        menu.input(Input::Type("Я".into()));
        assert_eq!(menu.input(Input::Enter), Effect::Stay);
        menu.input(Input::Backspace);
        assert_eq!(menu.input(Input::Enter), Effect::Invoke(1));
        assert_eq!(menu.input(Input::Dismiss), Effect::Close);
    }

    #[test]
    fn section_titles_in_either_language_find_their_commands() {
        for (group, queries) in [
            (Group::Session, &["Meeting", "Встреча"][..]),
            (Group::Audio, &["Audio", "Звук"]),
            (Group::AI, &["AI", "Answers", "ИИ", "Ответы"]),
            (Group::Sharing, &["Screen", "Sharing", "Захват", "Показ"]),
            (Group::Interface, &["Preferences", "Settings", "Настройки"]),
        ] {
            let (en, ru) = group.title();
            for query in queries.iter().copied().chain([en, ru]) {
                let mut menu = Menu::new(vec![Row::new("Test", "Тест", "", 1).group(group)], true);
                menu.input(Input::Type(query.to_owned()));
                assert_eq!(menu.input(Input::Enter), Effect::Invoke(1), "{query}");
            }
        }
    }

    #[test]
    fn section_lookup_prioritizes_relevant_controls_and_keeps_clear_out_of_finish() {
        for (query, expected) in [
            ("AI", "hint"),
            ("Audio", "source"),
            ("capture", "privacy"),
            ("settings", "language"),
            ("Интерфейс", "interface"),
            ("Finish", "confirm"),
            ("Завершение", "confirm"),
        ] {
            let mut rows = vec![
                Row::new("Hint", "Подсказать", "", "hint").group(Group::AI),
                Row::new("Pause meeting", "Пауза", "audio", "pause").group(Group::Session),
                Row::new("Pause microphone", "Микрофон", "capture", "source").group(Group::Audio),
                Row::capture_privacy(false, "privacy"),
                Row::new("Hide", "Скрыть", "settings", "hide").group(Group::Sharing),
                Row::new("Language", "Язык", "", "language").group(Group::Interface),
                Row::new("Interface", "Интерфейс", "", "interface").group(Group::Interface),
            ];
            rows.extend(Row::answer_commands(|action| Some(action.id())));
            rows.push(Row::end_meeting("confirm"));
            let mut menu = Menu::new(rows, false);
            menu.input(Input::Type(query.to_owned()));
            assert_eq!(
                menu.input(Input::Enter),
                Effect::Invoke(expected),
                "{query}"
            );
        }
    }

    #[test]
    fn exact_source_names_win_over_meeting_aliases_in_both_languages() {
        for query in ["Pause meeting audio", "ПРИОСТАНОВИТЬ ЗВУК ВСТРЕЧИ"] {
            let mut menu = Menu::new(
                vec![
                    Row::new("Pause meeting", "Приостановить встречу", "audio звук", 1)
                        .group(Group::Session),
                    Row::new(
                        "Pause meeting audio",
                        "Приостановить звук встречи",
                        "mute",
                        2,
                    )
                    .group(Group::Audio),
                ],
                true,
            );
            menu.input(Input::Type(query.to_owned()));
            assert!(menu
                .selection_text()
                .starts_with("Приостановить звук встречи"));
            assert_eq!(menu.input(Input::Enter), Effect::Invoke(2));
            menu.input(Input::Next);
            // Only the English query also matches the whole-meeting alias.
            // The Russian commands use different inflections of "meeting".
            assert_eq!(
                menu.input(Input::Enter),
                Effect::Invoke(if query.is_ascii() { 1 } else { 2 })
            );
        }
    }

    #[test]
    fn clicks_cannot_activate_a_replaced_menu_or_a_filtered_out_action() {
        let mut menu = actions();
        assert_eq!(menu.input(Input::Click(actions().id, 1)), Effect::Stay);
        menu.input(Input::Type("microphone".into()));
        assert_eq!(menu.input(Input::Click(menu.id, 1)), Effect::Stay);
        assert_eq!(menu.input(Input::Click(menu.id, 0)), Effect::Invoke(1));
    }

    #[test]
    fn end_meeting_stays_last_and_clear_joins_the_answer_commands() {
        let mut rows = Row::answer_commands(|action| Some(action.id()));
        rows.push(Row::position(false, "position"));
        rows.push(Row::new("End meeting…", "Завершить встречу…", "", "end").group(Group::End));
        let mut menu = Menu::new(rows, false);
        for expected in ["end", "position", "answer-clear"] {
            menu.input(Input::Previous);
            assert_eq!(menu.input(Input::Enter), Effect::Invoke(expected));
        }
        let end = menu.matches.len() - 1;
        assert!(menu.divider(end) && menu.heading(end).is_none());
        assert_eq!(menu.heading(0), Some("AI answers"));
    }

    #[test]
    fn unavailable_commands_explain_why_and_refuse_activation() {
        let mut menu = Menu::new(Row::<()>::answer_commands(|_| None), false);
        assert!(menu.selection_text().contains("No answer available"));
        assert_eq!(menu.explained, None);
        assert_eq!(menu.input(Input::Enter), Effect::Stay);
        assert_eq!(menu.explained, Some(0));
        assert_eq!(menu.row_reason(0), Some("No answer available"));
        menu.input(Input::Next);
        assert_eq!(menu.explained, None);
        assert_eq!(menu.input(Input::Click(menu.id, 0)), Effect::Stay);
        assert_eq!(menu.explained, Some(0));
    }

    #[test]
    fn an_answer_that_outlives_its_meeting_is_not_called_missing() {
        let rows = |russian| {
            let copy = |action| (action == AnswerAction::Copy).then_some(());
            let menu = Menu::new(Row::answer_commands(copy), russian);
            (0..menu.matches.len())
                .filter_map(|row| menu.row_reason(row).map(str::to_owned))
                .collect::<Vec<_>>()
        };
        // Pin, Detailed answer and Clear. Copy still works.
        let listening = "Available while the meeting is listening";
        assert_eq!(rows(false), [listening, DETAIL_REASON.0, listening]);
        let listening = "Доступно, пока идёт встреча";
        assert_eq!(rows(true), [listening, DETAIL_REASON.1, listening]);
    }

    #[test]
    fn unavailable_commands_stay_visible_without_a_search() {
        let mut rows = Row::answer_commands(|_| None);
        rows.push(Row::capture_privacy(false, 1));
        let menu = Menu::new(rows, false);
        assert_eq!(menu.matches.len(), 5);
        assert!(menu.selection_text().starts_with("Turn on screen privacy"));
    }

    #[test]
    fn refreshed_rows_keep_the_search_and_selection_and_retire_old_clicks() {
        let rows = || {
            vec![
                Row::new("Pause microphone", "Пауза микрофона", "mute", 1),
                Row::new("Pause meeting audio", "Пауза звука", "mute", 2),
            ]
        };
        let mut menu = Menu::new(rows(), false);
        let first = menu.id;
        menu.input(Input::Type("pause".into()));
        menu.input(Input::Next);
        menu.refresh(rows());
        assert_eq!(menu.id, first, "identical rows keep the menu");
        let mut changed = rows();
        changed.insert(0, Row::new("Pause meeting", "Пауза", "", 3));
        menu.refresh(changed);
        assert_ne!(menu.id, first);
        assert_eq!(menu.filter_text(), "pause");
        assert!(menu.selection_text().starts_with("Pause meeting audio"));
        assert_eq!(menu.input(Input::Click(first, 1)), Effect::Stay);
        assert_eq!(menu.input(Input::Enter), Effect::Invoke(2));
    }

    #[test]
    fn idle_menu_prioritizes_working_actions_and_search_explains_unavailable_ones() {
        let mut rows = Row::answer_commands(|_| None);
        rows.push(Row::capture_privacy(false, 1));
        let mut menu = Menu::new(rows, false);
        assert_eq!(menu.input(Input::Enter), Effect::Invoke(1));
        menu.input(Input::Type("copy answer".into()));
        assert!(menu.selection_text().contains("No answer available"));
        assert_eq!(menu.input(Input::Enter), Effect::Stay);
    }

    #[test]
    fn filtered_headings_follow_the_first_visible_action_in_each_group() {
        let mut menu = Menu::new(
            vec![
                Row::new("Pause", "Пауза", "", 1).group(Group::Audio),
                Row::new("Presentation", "Презентация", "screen", 2).group(Group::Sharing),
                Row::capture_privacy(false, 3),
            ],
            false,
        );
        assert_eq!(menu.heading(0), Some("Audio"));
        assert_eq!(menu.heading(1), Some("Screen and sharing"));
        assert_eq!(menu.heading(2), None);
        menu.input(Input::Type("запись".into()));
        assert_eq!(menu.heading(0), Some("Screen and sharing"));
        assert_eq!(menu.input(Input::Enter), Effect::Invoke(3));
        assert_eq!(menu.input(Input::Click(menu.id, 1)), Effect::Stay);
    }

    #[test]
    fn an_explained_reason_stays_while_other_rows_change() {
        let rows = |summary: Option<u8>| {
            vec![
                Row::new("Hint", "Подсказать", "", 1),
                match summary {
                    Some(action) => Row::new("Summary", "Итоги", "", action),
                    None => Row::new("Summary", "Итоги", "", 3).unavailable("Wait", "Подождите"),
                },
            ]
        };
        let mut menu = Menu::new(rows(None), false);
        menu.input(Input::Next);
        assert_eq!(menu.input(Input::Enter), Effect::Stay);
        assert_eq!(menu.explained, Some(1));
        let mut changed = rows(None);
        changed.push(Row::new("Copy answer", "Копировать ответ", "", 4));
        menu.refresh(changed);
        assert_eq!(menu.explained, Some(1));
        assert_eq!(menu.row_reason(1), Some("Wait"));
        assert_eq!(menu.row_reason(0), None);
        assert_eq!(menu.row_aside(1), Some("Wait"));
        // Once the command can run, the reason goes.
        menu.refresh(rows(Some(3)));
        assert_eq!(menu.explained, None);
    }

    #[test]
    fn a_row_that_loses_something_asks_once_more_before_it_runs() {
        let clear = |action| {
            Row::new("Clear", "Очистить", "", action)
                .detail("For good", "Навсегда")
                .confirm(("Clear it?", "Очистить это?"), ("Clear", "Очистить"))
        };
        let rows = |action| vec![Row::new("Copy", "Копировать", "", 1), clear(action)];
        let asked = || {
            let mut menu = Menu::new(rows(2), false);
            menu.input(Input::Next);
            assert_eq!(menu.input(Input::Enter), Effect::Stay);
            assert_eq!(menu.title(1), "Clear it?");
            assert_eq!(menu.verb(1), Some("Clear"));
            assert_eq!(menu.selection_text(), "Clear it? · 2 / 2 · For good");
            menu
        };
        assert_eq!(asked().input(Input::Enter), Effect::Invoke(2));
        let mut menu = asked();
        assert_eq!(
            menu.input(Input::Click(menu.id, 1)),
            Effect::Invoke(2),
            "a click answers it too"
        );
        // Escape takes back the question first, and only then closes.
        let mut menu = asked();
        assert_eq!(menu.input(Input::Dismiss), Effect::Stay);
        assert_eq!(menu.title(1), "Clear");
        assert_eq!(menu.verb(1), None);
        assert_eq!(menu.input(Input::Dismiss), Effect::Close);
        // Moving away or typing takes it back as well.
        for input in [Input::Previous, Input::Type("clear".into())] {
            let mut menu = asked();
            menu.input(input);
            assert_eq!(menu.asking, None);
        }
        // Other rows changing leave the question; a different target, such
        // as a new answer, has to be asked about again.
        let mut menu = asked();
        let mut more = rows(2);
        more.insert(0, Row::new("Hint", "Подсказать", "", 3));
        menu.refresh(more);
        assert_eq!(menu.title(2), "Clear it?");
        menu.refresh(rows(4));
        assert_eq!(menu.asking, None);
        assert_eq!(menu.input(Input::Enter), Effect::Stay);
        assert_eq!(menu.input(Input::Enter), Effect::Invoke(4));
    }

    #[test]
    fn a_row_ends_with_what_it_changes_until_it_cannot_run() {
        let row = || Row::new("Clear", "Очистить", "", 1).detail("For good", "Навсегда");
        let menu = Menu::new(vec![row(), row().unavailable("Wait", "Подождите")], true);
        assert_eq!(menu.row_aside(0), Some("Навсегда"));
        assert_eq!(menu.row_aside(1), Some("Подождите"));
        assert_eq!(menu.row_aside(2), None);
    }

    #[test]
    fn an_empty_result_repeats_the_search_and_suggests_words() {
        for (russian, found) in [
            (false, "Nothing matches “xyz”"),
            (true, "По запросу «xyz» ничего нет"),
        ] {
            let mut menu = Menu::new(vec![Row::capture_privacy(false, 1)], russian);
            menu.input(Input::Type("xyz ".into()));
            assert_eq!(menu.nothing_found().0, found);
            // VoiceOver keeps the shorter words it always had.
            assert_eq!(
                menu.selection_text(),
                menu.label(("No matching actions", "Ничего не найдено"))
            );
        }
    }

    #[test]
    fn joining_words_do_not_hide_a_row_found_by_an_earlier_name() {
        let mut menu = Menu::new(
            vec![Row::new("General…", "Основные…", "interface shortcuts", 1)],
            false,
        );
        menu.input(Input::Type("interface and shortcuts".into()));
        assert_eq!(menu.input(Input::Enter), Effect::Invoke(1));
    }
}
