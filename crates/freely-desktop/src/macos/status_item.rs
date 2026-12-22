use freely_mac_host::protocol::{HintShortcutAvailability, ToggleShortcutState};
use objc2::rc::Retained;
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadOnly};
use objc2_app_kit::{
    NSImage, NSMenu, NSMenuItem, NSStatusBar, NSStatusItem, NSVariableStatusItemLength,
};
use objc2_foundation::{ns_string, MainThreadMarker, NSObject, NSString};

struct MenuActions {
    handle: Box<dyn Fn(usize)>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = MenuActions]
    struct FreelyStatusMenuTarget;

    impl FreelyStatusMenuTarget {
        #[unsafe(method(freelyStatusMenuAction:))]
        fn dispatch(&self, item: &NSMenuItem) {
            (self.ivars().handle)(item.tag() as usize);
        }
    }
);

/// Menu entries that are not commands carry this tag, so `itemWithTag`
/// never confuses them with the command at index 0.
const NOTE_TAG: isize = -1;

pub struct StatusItem {
    bar: Retained<NSStatusBar>,
    item: Retained<NSStatusItem>,
    target: Retained<FreelyStatusMenuTarget>,
    toggle_note: Option<Retained<NSMenuItem>>,
    /// A disabled first line with the current state and its separator.
    state_line: Option<(Retained<NSMenuItem>, Retained<NSMenuItem>)>,
    title: Retained<NSString>,
}

fn toggle_label(shortcut: ToggleShortcutState, russian: bool) -> Option<String> {
    use HintShortcutAvailability::*;
    let label = match (shortcut.availability, russian) {
        (Available, false) => "Show or hide",
        (Available, true) => "Показать или скрыть",
        (Conflict, false) => "Show shortcut is already in use",
        (Conflict, true) => "Сочетание для показа окна уже занято",
        (Unavailable, false) => "Show shortcut is unavailable",
        (Unavailable, true) => "Сочетание для показа окна недоступно",
        (Disabled, _) => return None,
    };
    Some(format!("{label} · {}", shortcut.chord?.label()))
}

impl StatusItem {
    /// On current macOS the system can composite the menu bar outside our
    /// process. Keep the local menu operable without broadcasting its name.
    pub fn set_capture_privacy(&self, enabled: bool) {
        let Some(button) = self.item.button(self.target.mtm()) else {
            return;
        };
        if enabled {
            if let Some(symbol) = NSImage::imageWithSystemSymbolName_accessibilityDescription(
                ns_string!("shield.lefthalf.filled"),
                Some(&self.title),
            ) {
                button.setTitle(ns_string!(""));
                button.setImage(Some(&symbol));
                return;
            }
        }
        button.setImage(None);
        button.setTitle(&self.title);
    }

    pub fn set_toggle(&mut self, toggle: Option<ToggleShortcutState>, russian: bool) {
        let label = toggle.and_then(|state| toggle_label(state, russian));
        if let Some(entry) = &self.toggle_note {
            entry.setHidden(label.is_none());
            if let Some(label) = label {
                entry.setTitle(&NSString::from_str(&label));
            }
        } else if let (Some(label), Some(menu)) = (label, self.item.menu(self.target.mtm())) {
            let note = unsafe {
                menu.addItemWithTitle_action_keyEquivalent(
                    &NSString::from_str(&label),
                    None,
                    ns_string!(""),
                )
            };
            note.setEnabled(false);
            note.setTag(NOTE_TAG);
            self.toggle_note = Some(note);
        }
    }

    /// Shows a disabled first line such as "Listening · 12:34" above the
    /// commands, or removes it with `None`.
    pub fn set_state_line(&mut self, label: Option<&str>) {
        let mtm = self.target.mtm();
        match (&self.state_line, label) {
            (Some((line, separator)), label) => {
                line.setHidden(label.is_none());
                separator.setHidden(label.is_none());
                if let Some(label) = label {
                    line.setTitle(&NSString::from_str(label));
                }
            }
            (None, Some(label)) => {
                let Some(menu) = self.item.menu(mtm) else {
                    return;
                };
                let line = unsafe {
                    menu.insertItemWithTitle_action_keyEquivalent_atIndex(
                        &NSString::from_str(label),
                        None,
                        ns_string!(""),
                        0,
                    )
                };
                line.setEnabled(false);
                line.setTag(NOTE_TAG);
                let separator = NSMenuItem::separatorItem(mtm);
                separator.setTag(NOTE_TAG);
                menu.insertItem_atIndex(&separator, 1);
                self.state_line = Some((line, separator));
            }
            (None, None) => {}
        }
    }

    pub fn new<A: Clone + 'static>(
        mtm: MainThreadMarker,
        title: &str,
        items: &'static [(&'static str, A)],
        separate_last: bool,
        handle: impl Fn(A) + 'static,
    ) -> Self {
        let bar = NSStatusBar::systemStatusBar();
        let item = bar.statusItemWithLength(NSVariableStatusItemLength);
        if let Some(button) = item.button(mtm) {
            if let Some(window) = button.window() {
                freely_platform_mac::capture_privacy::protect(&window);
            }
        }
        let (menu, target) = Self::menu(mtm, items, handle);
        if separate_last && items.len() > 1 {
            let separator = NSMenuItem::separatorItem(mtm);
            separator.setTag(NOTE_TAG);
            menu.insertItem_atIndex(&separator, items.len() as isize - 1);
        }
        item.setMenu(Some(&menu));
        let status = Self {
            bar,
            item,
            target,
            toggle_note: None,
            state_line: None,
            title: NSString::from_str(title),
        };
        status.set_capture_privacy(freely_platform_mac::capture_privacy::enabled(mtm));
        status
    }

    /// Preserve the status item, menu, action targets and accessibility
    /// elements when the panel changes visibility or language.
    pub fn update_action(&self, index: usize, label: &str, hidden: bool) {
        if let Some(entry) = self
            .item
            .menu(self.target.mtm())
            .and_then(|menu| menu.itemWithTag(index as isize))
        {
            entry.setTitle(&NSString::from_str(label));
            entry.setHidden(hidden);
        }
    }

    fn menu<A: Clone + 'static>(
        mtm: MainThreadMarker,
        items: &'static [(&'static str, A)],
        handle: impl Fn(A) + 'static,
    ) -> (Retained<NSMenu>, Retained<FreelyStatusMenuTarget>) {
        let target = FreelyStatusMenuTarget::alloc(mtm).set_ivars(MenuActions {
            handle: Box::new(move |index| {
                if let Some((_, action)) = items.get(index) {
                    handle(action.clone());
                }
            }),
        });
        let target: Retained<FreelyStatusMenuTarget> = unsafe { msg_send![super(target), init] };
        let menu = NSMenu::new(mtm);
        for (index, (label, _)) in items.iter().enumerate() {
            // The retained target implements this selector for the lifetime of the menu.
            let entry = unsafe {
                menu.addItemWithTitle_action_keyEquivalent(
                    &NSString::from_str(label),
                    Some(sel!(freelyStatusMenuAction:)),
                    ns_string!(""),
                )
            };
            entry.setTag(index as isize);
            unsafe { entry.setTarget(Some(target.as_ref())) };
        }
        (menu, target)
    }
}

impl Drop for StatusItem {
    fn drop(&mut self) {
        // Changing visibility also changes the menu bar's saved preference.
        self.bar.removeStatusItem(&self.item);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_storage::{ShortcutChord, ShortcutModifiers};

    #[test]
    fn shortcut_notes_reflect_the_current_registration_and_language() {
        let mut state = ToggleShortcutState {
            chord: Some(ShortcutChord::MACOS_TOGGLE),
            availability: HintShortcutAvailability::Available,
        };
        assert_eq!(
            toggle_label(state, false).as_deref(),
            Some("Show or hide · ⌘\\")
        );
        assert_eq!(
            toggle_label(state, true).as_deref(),
            Some("Показать или скрыть · ⌘\\")
        );
        state.chord = Some(ShortcutChord::new(13, ShortcutModifiers::CONTROL));
        state.availability = HintShortcutAvailability::Conflict;
        assert_eq!(
            toggle_label(state, false).as_deref(),
            Some("Show shortcut is already in use · ⌃W")
        );
        state.availability = HintShortcutAvailability::Disabled;
        assert_eq!(toggle_label(state, false), None);
    }
}
