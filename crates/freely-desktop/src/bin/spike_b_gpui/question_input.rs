use anyhow::{ensure, Context as _};
use objc2::rc::autoreleasepool;
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSEvent, NSEventModifierFlags, NSEventType,
    NSTextInputClient, NSView,
};
use objc2_foundation::{ns_string, MainThreadMarker, NSPoint, NSRange, NSRect, NSSize};
use std::cell::Cell;
use std::rc::Rc;

use freely_desktop::macos_question_input::{QuestionEditor, QuestionInput};

pub const EDITOR_HEIGHT: f64 = 52.0;
const EDITOR_MARGIN: f64 = 16.0;
const RETURN_KEY: u16 = 36;
const KEYPAD_ENTER_KEY: u16 = 76;

pub fn install(content: &NSView, gpui_view: &NSView, mtm: MainThreadMarker) {
    let submissions = Cell::new(0u32);
    let input = QuestionInput::install(
        content,
        gpui_view,
        mtm,
        NSSize::new(EDITOR_MARGIN, EDITOR_MARGIN),
        EDITOR_HEIGHT,
        move |_| {
            submissions.set(submissions.get().saturating_add(1));
            eprintln!("Question submissions in this probe: {}", submissions.get());
        },
    );
    input.restore("How does cancellation fence stale turns?", [0, 0], 0.0);
}

pub fn run_windowless_smoke() -> anyhow::Result<()> {
    let mtm = MainThreadMarker::new().context("the text input smoke requires the main thread")?;
    autoreleasepool(|_| {
        let app = NSApplication::sharedApplication(mtm);
        ensure!(
            app.activationPolicy() == NSApplicationActivationPolicy::Prohibited
                || app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited),
            "could not set the smoke process to a non-activating policy"
        );
        let submissions = Rc::new(Cell::new(0u32));
        let count = submissions.clone();
        let editor = QuestionEditor::new(
            mtm,
            NSRect::new(NSPoint::ZERO, NSSize::new(224.0, 52.0)),
            move |_| count.set(count.get() + 1),
        );
        editor.setEditable(true);
        editor.setRichText(false);
        ensure!(editor.needsPanelToBecomeKey());

        let composition = ns_string!("かな");
        // NSTextInputClient accepts NSString or NSAttributedString.
        unsafe {
            editor.setMarkedText_selectedRange_replacementRange(
                composition.as_ref(),
                NSRange::new(composition.length(), 0),
                NSRange::new(0, 0),
            );
        }
        ensure!(
            editor.hasMarkedText(),
            "AppKit rejected the marked-text fixture"
        );
        dispatch_key(&editor, RETURN_KEY, NSEventModifierFlags::empty())?;
        ensure!(submissions.get() == 0, "Return submitted marked text");

        editor.unmarkText();
        ensure!(!editor.hasMarkedText());
        dispatch_key(&editor, RETURN_KEY, NSEventModifierFlags::Shift)?;
        ensure!(submissions.get() == 0, "Shift-Return submitted");
        dispatch_key(&editor, RETURN_KEY, NSEventModifierFlags::empty())?;
        dispatch_key(&editor, KEYPAD_ENTER_KEY, NSEventModifierFlags::empty())?;
        ensure!(
            submissions.get() == 2,
            "Return and keypad Enter must each submit once outside composition"
        );
        ensure!(
            app.windows().iter().all(|window| !window.isVisible()),
            "AppKit exposed a visible window during the input smoke"
        );
        ensure!(!app.isActive(), "AppKit activated the input smoke process");
        println!("Windowless AppKit input smoke passed.");
        Ok(())
    })
}

fn dispatch_key(
    editor: &QuestionEditor,
    key_code: u16,
    flags: NSEventModifierFlags,
) -> anyhow::Result<()> {
    let characters = if key_code == KEYPAD_ENTER_KEY {
        ns_string!("\u{3}")
    } else {
        ns_string!("\r")
    };
    let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
        NSEventType::KeyDown,
        NSPoint::ZERO,
        flags,
        0.0,
        0,
        None,
        characters,
        characters,
        false,
        key_code,
    )
    .context("could not construct the text-entry fixture")?;
    editor.keyDown(&event);
    Ok(())
}
