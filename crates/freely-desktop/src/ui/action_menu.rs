//! A transient menu. Search edits never enter a meeting draft or the saved panel snapshot.
mod row;
mod view;

pub use row::{Group, Row};
pub use view::Colors;

use gpui::ScrollHandle;
use unicode_segmentation::UnicodeSegmentation;
use uuid::Uuid;

const QUERY_BYTES: usize = 128;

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
}

#[derive(Debug, PartialEq, Eq)]
pub enum Effect<T> {
    Stay,
    Close,
    Invoke(T),
}

impl<T: Copy> Menu<T> {
    pub fn new(mut rows: Vec<Row<T>>, russian: bool) -> Self {
        // Clearing an answer and ending a meeting share a separate final
        // section. Keep all other groups and their keyboard order intact.
        rows.sort_by_key(|row| row.group == Some(Group::End));
        let mut menu = Self {
            id: Uuid::new_v4(),
            selected: 0,
            query: String::new(),
            matches: Vec::with_capacity(rows.len()),
            rows,
            russian,
            scroll: ScrollHandle::new(),
        };
        menu.filter();
        menu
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
        // Leave room for the next group when no answer is available. A
        // search still finds disabled commands and explains what they need.
        let show_unavailable =
            !query.trim().is_empty() || self.rows.iter().all(|row| row.action.is_none());
        self.matches.clear();
        self.matches
            .extend(self.rows.iter().enumerate().filter_map(|(i, row)| {
                let in_category = category.is_some() && row.group == category;
                ((show_unavailable || row.action.is_some()) && (in_category || row.matches(&query)))
                    .then_some(i)
            }));
        // Prefer enabled commands in the requested section, then direct
        // matches from other sections. Keep named controls such as
        // "Interface and shortcuts" ahead of their section's other rows.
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
        self.selected = 0;
    }

    // Headers live inside the first matching item's layout. They never take a
    // scroll index, accept clicks or become a keyboard selection of their own.
    fn heading(&self, position: usize) -> Option<&'static str> {
        let group = self.rows[*self.matches.get(position)?].group?;
        if position > 0 && self.rows[self.matches[position - 1]].group == Some(group) {
            return None;
        }
        Some(self.label(group.title()))
    }

    pub fn input(&mut self, input: Input) -> Effect<T> {
        let count = self.matches.len();
        match input {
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
            Input::Enter if count > 0 => return self.run(self.matches[self.selected]),
            Input::Click(id, index) if id == self.id && self.matches.contains(&index) => {
                return self.run(index);
            }
            _ => return Effect::Stay,
        }
        self.scroll.scroll_to_item(self.selected);
        Effect::Stay
    }

    fn run(&self, index: usize) -> Effect<T> {
        self.rows[index].action.map_or(Effect::Stay, Effect::Invoke)
    }

    /// The native accessibility bridge uses each original command's stable
    /// identifier. A press still goes through the menu identity and filter.
    pub fn row_action(&self, index: usize) -> Option<T> {
        self.rows.get(index)?.action
    }

    pub fn filter_text(&self) -> String {
        if self.query.is_empty() {
            self.label(("Search actions", "Поиск действий")).into()
        } else {
            self.query.clone()
        }
    }

    pub fn selection_text(&self) -> String {
        match self.matches.get(self.selected) {
            Some(&i) => {
                let row = &self.rows[i];
                let mut value = format!(
                    "{} · {} / {}",
                    self.label(row.name),
                    self.selected + 1,
                    self.matches.len()
                );
                if row.action.is_none() {
                    value.push_str(" · ");
                    value.push_str(self.label(row.reason));
                }
                value
            }
            None => self
                .label(("No matching actions", "Ничего не найдено"))
                .into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn actions() -> Menu<u8> {
        Menu::new(
            vec![
                Row::new("Pause microphone", "Пауза микрофона", "mute", 1),
                Row::new("Pause computer audio", "Пауза звука", "mute", 2),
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
                Row::new("Interface", "Интерфейс и клавиши", "", "interface")
                    .group(Group::Interface),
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
    fn the_last_two_commands_are_isolated_from_copy_and_other_routine_commands() {
        let mut rows = Row::answer_commands(|action| Some(action.id()));
        rows.push(Row::position(false, "position"));
        rows.push(Row::new("End meeting…", "Завершить встречу…", "", "end").group(Group::End));
        let mut menu = Menu::new(rows, false);
        for expected in ["end", "answer-clear", "position"] {
            menu.input(Input::Previous);
            assert_eq!(menu.input(Input::Enter), Effect::Invoke(expected));
        }
    }

    #[test]
    fn unavailable_commands_explain_why_and_refuse_activation() {
        let mut menu = Menu::new(Row::<()>::answer_commands(|_| None), false);
        assert!(menu.selection_text().contains("No answer available"));
        assert_eq!(menu.input(Input::Enter), Effect::Stay);
        assert_eq!(menu.input(Input::Click(menu.id, 0)), Effect::Stay);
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
}
