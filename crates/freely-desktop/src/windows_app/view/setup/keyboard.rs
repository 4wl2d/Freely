//! Where the keyboard is after Tab and after a page has changed.
use crate::windows_app::view::page;
use crate::windows_app::SetupWindow;
use gpui::{App, Context, Window};

/// Whether `page` only shows other rows of the list on `last`. A field that
/// narrows the list down keeps the keyboard then.
fn same_page(last: &str, page: &str) -> bool {
    let name = |id| str::trim_end_matches(id, "-odd").to_owned();
    name(last) == name(page)
}

impl SetupWindow {
    /// A page begins with the keyboard in the page itself. What stands around
    /// every page, such as Privacy, would keep it otherwise, and Enter would
    /// press that instead of the button that says Enter. What was given the
    /// keyboard together with the page keeps it, and so does a field that
    /// asks for it.
    pub(in crate::windows_app::view) fn turn_to(
        &mut self,
        page: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let before = std::mem::replace(&mut self.keyboard, window.focused(cx));
        if !same_page(self.page_scroll.0, page) && before == self.keyboard {
            window.focus(&self.action_focus);
            self.keyboard = Some(self.action_focus.clone());
        }
    }

    /// Brings the control that Tab went to into sight. An editor in the
    /// Settings window scrolls by itself.
    pub(in crate::windows_app::view) fn follow_keyboard(&self, window: &Window, cx: &mut App) {
        if self.primary_window(window) || self.settings_chrome_visible() {
            page::show_focused(self.scroll_in(window), window, cx);
        } else {
            page::show_keyboard(window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::same_page;

    #[test]
    fn another_page_of_a_list_is_no_other_page() {
        assert!(same_page("answer-models", "answer-models-odd"));
        assert!(same_page("answer-models-odd", "answer-models"));
        assert!(!same_page("answer-models-odd", "answer-review"));
        assert!(!same_page("guide-answers", "guide-review"));
    }
}
