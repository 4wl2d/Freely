use objc2::rc::Retained;
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadOnly};
use objc2_app_kit::{NSMenu, NSMenuItem, NSStatusBar, NSStatusItem, NSVariableStatusItemLength};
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

pub struct StatusItem {
    bar: Retained<NSStatusBar>,
    item: Retained<NSStatusItem>,
    target: Retained<FreelyStatusMenuTarget>,
}

impl StatusItem {
    pub fn add_note(&self, label: &str) {
        if let Some(menu) = self.item.menu(self.target.mtm()) {
            let entry = unsafe {
                menu.addItemWithTitle_action_keyEquivalent(
                    &NSString::from_str(label),
                    None,
                    ns_string!(""),
                )
            };
            entry.setEnabled(false);
        }
    }

    pub fn new<A: Clone + 'static>(
        mtm: MainThreadMarker,
        title: &str,
        items: &'static [(&'static str, A)],
        handle: impl Fn(A) + 'static,
    ) -> Self {
        let bar = NSStatusBar::systemStatusBar();
        let item = bar.statusItemWithLength(NSVariableStatusItemLength);
        if let Some(button) = item.button(mtm) {
            button.setTitle(&NSString::from_str(title));
        }
        let (menu, target) = Self::menu(mtm, items, handle);
        item.setMenu(Some(&menu));
        Self { bar, item, target }
    }

    /// Change commands without ever removing the resident status item.
    pub fn replace_menu<A: Clone + 'static>(
        &mut self,
        items: &'static [(&'static str, A)],
        handle: impl Fn(A) + 'static,
    ) {
        let (menu, target) = Self::menu(self.target.mtm(), items, handle);
        self.item.setMenu(Some(&menu));
        self.target = target;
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
