//! A list of models that is too long to read: what was typed over it, and
//! which page of what that leaves is on screen.
use super::editor::PAGE_SIZE;
use crate::windows_app::text_field::TextField;
use crate::windows_app::SetupWindow;
use freely_desktop::model_list::Shelf;
use gpui::{App, AppContext, Context, Entity, Subscription};

#[derive(Default)]
pub(in crate::windows_app) struct Finder {
    pub(in crate::windows_app) shelf: Shelf<PAGE_SIZE>,
    pub(in crate::windows_app) field: Option<Entity<TextField>>,
    _watch: Option<Subscription>,
}

impl Finder {
    /// `find` hears about every change of the field. It asks [`Self::typed`]
    /// whether the change is news.
    pub(in crate::windows_app) fn new(
        cx: &mut Context<SetupWindow>,
        find: fn(&mut SetupWindow, &Entity<TextField>, &mut Context<SetupWindow>),
    ) -> Self {
        let field = cx.new(|cx| TextField::endpoint(String::new(), cx));
        let watch = cx.observe(&field, move |this, field, cx| find(this, &field, cx));
        Self {
            shelf: Shelf::default(),
            field: Some(field),
            _watch: Some(watch),
        }
    }

    /// What `field` says, when it belongs to this list and says something new.
    pub(in crate::windows_app) fn typed(
        &self,
        field: &Entity<TextField>,
        cx: &App,
    ) -> Option<String> {
        let typed = field.read(cx).value().trim();
        (self.field.as_ref() == Some(field) && typed != self.shelf.typed())
            .then(|| typed.to_owned())
    }

    /// The model of a row that is on the page. A `typed` one that the service
    /// does not list stands under every page, where its name was offered.
    pub(super) fn model<'a>(
        &self,
        row: usize,
        models: &'a [String],
        typed: Option<&'a str>,
    ) -> Option<&'a str> {
        if row == models.len() {
            return typed;
        }
        let shown = self.shelf.shows(row, models);
        models.get(row).filter(|_| shown).map(String::as_str)
    }

    /// Starts over with a list whose `model` is in use.
    pub(in crate::windows_app) fn open_at(&mut self, model: Option<usize>) {
        self.shelf.open_at(model);
    }

    /// Forgets what was typed, for a list that is about to be read anew.
    pub(in crate::windows_app) fn clear(&mut self, cx: &mut Context<SetupWindow>) {
        self.open_at(None);
        if let Some(field) = &self.field {
            field.update(cx, |field, cx| field.set(String::new(), cx));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_typed_model_is_in_sight_on_every_page() {
        // More models than fit on a page have the name in theirs.
        let models: Vec<_> = (0..=PAGE_SIZE)
            .map(|index| format!("gpt-4-{index}"))
            .collect();
        let mut finder = Finder::default();
        finder.shelf.find("gpt-4");
        let last = models.len() - 1;
        assert_eq!(finder.model(last + 1, &models, None), None);
        for turned in [false, true] {
            let page = usize::from(turned);
            assert_eq!(finder.shelf.turn(page, &models), turned);
            assert_eq!(
                finder.model(last + 1, &models, Some("gpt-4")),
                Some("gpt-4")
            );
            // Of the list itself, only the rows of the page count.
            assert_eq!(finder.model(last, &models, Some("gpt-4")).is_some(), turned);
            assert_eq!(finder.model(0, &models, None).is_some(), !turned);
        }
    }
}
