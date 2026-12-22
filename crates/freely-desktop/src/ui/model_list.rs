//! A service may list hundreds of models. The list comes in pages, and a name
//! typed above it narrows it down.

/// What was typed to find a model, and which page of what that leaves, with
/// `PAGE` models to a page.
#[derive(Clone, Debug, Default)]
pub struct Shelf<const PAGE: usize> {
    typed: String,
    page: usize,
    /// The model that is in use. It comes first, so the list opens with it in
    /// sight, under what the page says about the cost.
    first: Option<usize>,
}

/// One page of the list: places in the whole catalog.
#[derive(Debug, PartialEq, Eq)]
pub struct Shown {
    pub rows: Vec<usize>,
    pub page: usize,
    /// How many models fit what was typed.
    pub found: usize,
}

impl<const PAGE: usize> Shelf<PAGE> {
    pub fn typed(&self) -> &str {
        &self.typed
    }

    /// A list on one page is read faster than its name is typed.
    pub fn needs_search(&self, models: usize) -> bool {
        models > PAGE
    }

    /// Starts over, with the model that is in use at the top. Another choice
    /// leaves the rows where they are.
    pub fn open_at(&mut self, model: Option<usize>) {
        *self = Self {
            first: model,
            ..Self::default()
        };
    }

    pub fn find(&mut self, typed: &str) {
        self.typed = typed.trim().to_owned();
        self.page = 0;
    }

    pub fn shown<N: AsRef<str>>(&self, names: &[N]) -> Shown {
        let found = self.found(names);
        Shown {
            rows: found
                .iter()
                .skip(self.page * PAGE)
                .take(PAGE)
                .copied()
                .collect(),
            page: self.page,
            found: found.len(),
        }
    }

    /// Whether this model is on the page people see. A press that was meant
    /// for another page chooses nothing.
    pub fn shows<N: AsRef<str>>(&self, model: usize, names: &[N]) -> bool {
        self.shown(names).rows.contains(&model)
    }

    /// False when the page is there already, or does not exist.
    pub fn turn<N: AsRef<str>>(&mut self, page: usize, names: &[N]) -> bool {
        let there = page != self.page && page < self.found(names).len().div_ceil(PAGE);
        if there {
            self.page = page;
        }
        there
    }

    /// Every word that was typed is somewhere in the name, so "gpt mini"
    /// finds "gpt-4o-mini".
    fn found<N: AsRef<str>>(&self, names: &[N]) -> Vec<usize> {
        let words = self
            .typed
            .split_whitespace()
            .map(str::to_lowercase)
            .collect::<Vec<_>>();
        let mut found = names
            .iter()
            .enumerate()
            .filter(|(_, name)| {
                let name = name.as_ref().to_lowercase();
                words.iter().all(|word| name.contains(word))
            })
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        found.sort_by_key(|index| Some(*index) != self.first);
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names() -> Vec<String> {
        (0..20)
            .map(|index| format!("model-{index}"))
            .chain(["GPT-4o-mini".into(), "gpt-4o".into()])
            .collect()
    }

    #[test]
    fn a_typed_name_narrows_the_list_from_its_first_page() {
        let names = names();
        let mut shelf = Shelf::<8>::default();
        assert!(shelf.turn(2, &names));
        assert_eq!(shelf.shown(&names).rows, (16..22).collect::<Vec<_>>());
        shelf.find("  gpt MINI ");
        assert_eq!(
            shelf.shown(&names),
            Shown {
                rows: vec![20],
                page: 0,
                found: 1
            }
        );
        shelf.find("nothing like it");
        assert!(shelf.shown(&names).rows.is_empty());
        shelf.find("");
        assert_eq!(shelf.shown(&names).found, names.len());
        assert!(shelf.needs_search(9) && !shelf.needs_search(8));
    }

    #[test]
    fn the_model_in_use_leads_the_list_and_moves_no_other() {
        let names = names();
        let mut shelf = Shelf::<8>::default();
        shelf.open_at(Some(17));
        assert_eq!(shelf.shown(&names).rows, [17, 0, 1, 2, 3, 4, 5, 6]);
        assert!(shelf.turn(2, &names));
        // It is in the list once.
        assert_eq!(shelf.shown(&names).rows, [15, 16, 18, 19, 20, 21]);
        shelf.find("model-1");
        assert_eq!(shelf.shown(&names).rows[..3], [17, 1, 10]);
        shelf.open_at(None);
        assert_eq!(shelf.shown(&names).rows, (0..8).collect::<Vec<_>>());
    }

    #[test]
    fn pages_turn_only_to_pages_that_exist() {
        let names = names();
        let mut shelf = Shelf::<8>::default();
        assert!(shelf.shows(7, &names) && !shelf.shows(8, &names));
        assert!(!shelf.turn(0, &names));
        assert!(shelf.turn(2, &names));
        assert!(!shelf.turn(3, &names));
        assert!(!shelf.shows(7, &names));
        // What is left after a name was typed has fewer pages.
        shelf.find("gpt");
        assert!(!shelf.turn(1, &names));
        assert!(shelf.shows(20, &names));
    }
}
