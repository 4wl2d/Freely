use super::{Message, EDITOR_HEIGHT};
use anyhow::{bail, ensure, Context as _};
use block2::RcBlock;
use freely_desktop::macos_question_input::QuestionInput;
use freely_mac_host::protocol::{PanelSnapshot, ShellAction};
use freely_platform_mac::panel::{
    configure_floating_panel, frontmost_app_pid, restore_frontmost_app, show_passive, PhysicalKey,
};
use gpui::Window;
use objc2::rc::{Retained, Weak};
use objc2::runtime::AnyObject;
use objc2_app_kit::{
    NSEvent, NSEventMask, NSEventModifierFlags, NSEventType, NSTextInputClient, NSView, NSWindow,
    NSWindowAnimationBehavior,
};
use objc2_foundation::{ns_string, MainThreadMarker, NSSize};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::cell::Cell;
use std::ptr::NonNull;
use std::rc::Rc;
use tokio::sync::mpsc::UnboundedSender;

const MARGIN: f64 = 16.0;
const EDITOR_TOP: f64 = MARGIN + 26.0 + 12.0;

pub struct NativePanel {
    pub window: Retained<NSWindow>,
    pub question: QuestionInput,
    editor_visible: Rc<Cell<bool>>,
    previous_frontmost: Rc<Cell<Option<i32>>>,
    local_monitor: Retained<AnyObject>,
}

impl NativePanel {
    pub fn new(
        window: &Window,
        mtm: MainThreadMarker,
        snapshot: &PanelSnapshot,
        send: UnboundedSender<Message>,
    ) -> anyhow::Result<Self> {
        let handle = HasWindowHandle::window_handle(window)
            .map_err(|error| anyhow::anyhow!("cannot obtain the GPUI window: {error}"))?;
        let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
            bail!("GPUI did not supply an AppKit window handle");
        };
        // GPUI owns the NSView for as long as the window handle is borrowed.
        let view = unsafe { &*handle.ns_view.cast::<NSView>().as_ptr() };
        let window = view.window().context("GPUI view has no AppKit window")?;
        let content = window
            .contentView()
            .context("GPUI panel has no content view")?;
        configure_floating_panel(&window, true, mtm);
        window.setTitle(ns_string!("Freely"));
        window.setMinSize(NSSize::new(520.0, 360.0));
        let submit = send.clone();
        let question = QuestionInput::install(
            &content,
            view,
            mtm,
            NSSize::new(MARGIN, EDITOR_TOP),
            EDITOR_HEIGHT,
            move |question| {
                let _ = submit.send(Message::Action(ShellAction::Ask { question }));
            },
        );
        question.restore(&snapshot.draft, snapshot.selection, snapshot.draft_scroll);

        let previous_frontmost = Rc::new(Cell::new(None));
        let editor_visible = Rc::new(Cell::new(true));
        remember_frontmost(&previous_frontmost);
        let local_monitor = install_local_monitor(
            &window,
            &question,
            view,
            mtm,
            previous_frontmost.clone(),
            editor_visible.clone(),
            send,
        )
        .context("could not install panel input monitor")?;
        Ok(Self {
            window,
            question,
            editor_visible,
            previous_frontmost,
            local_monitor,
        })
    }

    pub fn show(&self) -> anyhow::Result<()> {
        show_passive(&self.window);
        ensure!(self.window.isVisible(), "the GPUI panel did not appear");
        Ok(())
    }

    pub fn focus_question(&self) {
        remember_frontmost(&self.previous_frontmost);
        self.window.makeKeyWindow();
        self.window.makeFirstResponder(Some(&self.question.editor));
    }

    pub fn set_editor_visible(&self, visible: bool) {
        self.editor_visible.set(visible);
        if let Some(scroll) = self.question.editor.enclosingScrollView() {
            scroll.setHidden(!visible);
        }
    }

    pub fn hide(&self) -> anyhow::Result<()> {
        let own_pid = std::process::id() as i32;
        let before = frontmost_app_pid();
        let previous = self.previous_frontmost.get();
        let held_focus =
            before == Some(own_pid) || (self.window.isKeyWindow() && before == previous);
        self.window
            .setAnimationBehavior(NSWindowAnimationBehavior::None);
        self.window.orderOut(None);
        ensure!(
            !self.window.isVisible(),
            "the GPUI panel remained visible after Hide"
        );

        // A non-activating panel normally yields keyboard focus when ordered out.
        // Restore explicitly only if Freely still owns activation after that step.
        if let Some(previous) = previous {
            if held_focus && frontmost_app_pid() == Some(own_pid) {
                restore_frontmost_app(previous);
            }
        }
        Ok(())
    }
}

impl Drop for NativePanel {
    fn drop(&mut self) {
        // The token is from addLocalMonitorForEventsMatchingMask:handler:.
        unsafe { NSEvent::removeMonitor(&self.local_monitor) };
    }
}

fn remember_frontmost(previous: &Cell<Option<i32>>) {
    if let Some(pid) = frontmost_app_pid().filter(|pid| *pid != std::process::id() as i32) {
        previous.set(Some(pid));
    }
}

fn install_local_monitor(
    window: &NSWindow,
    question: &QuestionInput,
    gpui_view: &NSView,
    mtm: MainThreadMarker,
    previous_frontmost: Rc<Cell<Option<i32>>>,
    editor_visible: Rc<Cell<bool>>,
    send: UnboundedSender<Message>,
) -> Option<Retained<AnyObject>> {
    let window = Weak::new(window);
    let editor = Weak::new(&*question.editor);
    let gpui_view = Weak::new(gpui_view);
    let callback = RcBlock::new(move |event: NonNull<NSEvent>| {
        // AppKit delivers a live NSEvent on the main thread.
        let native = unsafe { event.as_ref() };
        let Some(window) = window.load().filter(|window| {
            native
                .window(mtm)
                .is_some_and(|target| Retained::as_ptr(&target) == Retained::as_ptr(window))
        }) else {
            return event.as_ptr();
        };
        if native.r#type() == NSEventType::LeftMouseDown {
            remember_frontmost(&previous_frontmost);
            if !editor_visible.get() {
                if let Some(gpui_view) = gpui_view.load() {
                    window.makeKeyWindow();
                    window.makeFirstResponder(Some(&gpui_view));
                }
            }
            return event.as_ptr();
        }
        let modifiers = native.modifierFlags()
            & (NSEventModifierFlags::Command
                | NSEventModifierFlags::Control
                | NSEventModifierFlags::Option
                | NSEventModifierFlags::Shift);
        let escape_for_panel =
            modifiers.is_empty() && !editor.load().is_some_and(|editor| editor.hasMarkedText());
        match PhysicalKey::from_macos_keycode(native.keyCode()) {
            Some(PhysicalKey::W) if modifiers == NSEventModifierFlags::Command => {}
            Some(PhysicalKey::Escape) if escape_for_panel => {}
            _ => return event.as_ptr(),
        }
        if !native.isARepeat() {
            let _ = send.send(Message::Action(ShellAction::Hide));
        }
        std::ptr::null_mut()
    });
    // Return the same live pointer to continue delivery, or null to consume it.
    unsafe {
        NSEvent::addLocalMonitorForEventsMatchingMask_handler(
            NSEventMask::KeyDown | NSEventMask::LeftMouseDown,
            &callback,
        )
    }
}
