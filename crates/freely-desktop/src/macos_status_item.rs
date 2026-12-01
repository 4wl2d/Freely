use freely_mac_host::protocol::ShellAction;
use objc2::rc::Retained;
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadOnly};
use objc2_app_kit::{NSMenu, NSMenuItem, NSStatusBar, NSStatusItem, NSVariableStatusItemLength};
use objc2_foundation::{ns_string, MainThreadMarker, NSObject, NSString};

struct MenuActions {
    items: &'static [(&'static str, ShellAction)],
    handle: Box<dyn Fn(ShellAction)>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = MenuActions]
    struct FreelyStatusMenuTarget;

    impl FreelyStatusMenuTarget {
        #[unsafe(method(freelyStatusMenuAction:))]
        fn dispatch(&self, item: &NSMenuItem) {
            let actions = self.ivars();
            if let Some((_, action)) = actions.items.get(item.tag() as usize) {
                (actions.handle)(action.clone());
            }
        }
    }
);

pub struct StatusItem {
    bar: Retained<NSStatusBar>,
    item: Retained<NSStatusItem>,
    _target: Retained<FreelyStatusMenuTarget>,
}

impl StatusItem {
    pub fn new(
        mtm: MainThreadMarker,
        title: &str,
        items: &'static [(&'static str, ShellAction)],
        handle: impl Fn(ShellAction) + 'static,
    ) -> Self {
        let target = FreelyStatusMenuTarget::alloc(mtm).set_ivars(MenuActions {
            items,
            handle: Box::new(handle),
        });
        let target: Retained<FreelyStatusMenuTarget> = unsafe { msg_send![super(target), init] };
        let bar = NSStatusBar::systemStatusBar();
        let item = bar.statusItemWithLength(NSVariableStatusItemLength);
        if let Some(button) = item.button(mtm) {
            button.setTitle(&NSString::from_str(title));
        }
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
        item.setMenu(Some(&menu));
        Self {
            bar,
            item,
            _target: target,
        }
    }
}

impl Drop for StatusItem {
    fn drop(&mut self) {
        // Changing visibility also changes the menu bar's saved preference.
        self.bar.removeStatusItem(&self.item);
    }
}
