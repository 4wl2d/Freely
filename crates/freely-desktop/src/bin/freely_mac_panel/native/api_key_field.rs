use objc2::rc::Retained;
use objc2_app_kit::{
    NSAccessibility, NSAutoresizingMaskOptions, NSSecureTextField, NSSecureTextFieldCell,
    NSTextField, NSView, NSWindowOrderingMode,
};
use objc2_foundation::{ns_string, MainThreadMarker, NSPoint, NSRect, NSSize, NSString};

pub struct ApiKeyField {
    field: Retained<NSSecureTextField>,
}

impl ApiKeyField {
    /// Uses the same content-relative top and left offsets as the panel's other native fields.
    pub fn install(
        content: &NSView,
        gpui_view: &NSView,
        mtm: MainThreadMarker,
        top_left: NSPoint,
        right_margin: f64,
        height: f64,
    ) -> Self {
        let field = NSSecureTextField::new(mtm);
        let bounds = content.bounds();
        field.setFrame(NSRect::new(
            NSPoint::new(
                bounds.origin.x + top_left.x,
                bounds.origin.y + bounds.size.height - top_left.y - height,
            ),
            NSSize::new(
                (bounds.size.width - top_left.x - right_margin).max(0.0),
                height,
            ),
        ));
        field.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewMinYMargin,
        );
        field.setUsesSingleLineMode(true);
        field.setEditable(true);
        field.setSelectable(true);
        field.setBezeled(true);
        field.setDrawsBackground(true);
        if let Some(cell) = field.cell() {
            cell.setAllowsUndo(false);
            if let Ok(secure_cell) = cell.downcast::<NSSecureTextFieldCell>() {
                secure_cell.setEchosBullets(true);
            }
        }
        field.setAccessibilityLabel(Some(ns_string!("API key")));
        field.setHidden(true);
        content.addSubview_positioned_relativeTo(
            &field,
            NSWindowOrderingMode::Above,
            Some(gpui_view),
        );
        Self { field }
    }

    /// Provides the input control to the panel's existing click-to-focus hit testing.
    pub fn control(&self) -> &NSTextField {
        &self.field
    }

    pub fn set_labels(&self, accessibility_label: &str, placeholder: &str) {
        self.field
            .setAccessibilityLabel(Some(&NSString::from_str(accessibility_label)));
        self.field
            .setPlaceholderString(Some(&NSString::from_str(placeholder)));
    }

    pub fn set_visible(&self, visible: bool) {
        if !visible {
            self.clear();
        }
        self.field.setHidden(!visible);
    }

    pub fn has_input(&self) -> bool {
        !self.field.isHidden()
            && self.field.currentEditor().map_or_else(
                || self.field.stringValue().length() > 0,
                |editor| editor.string().length() > 0,
            )
    }

    /// Returns the user's pending input and clears both the active edit and the committed value.
    pub fn read_and_clear(&self) -> String {
        let value = if self.field.isHidden() {
            String::new()
        } else {
            self.field.currentEditor().map_or_else(
                || self.field.stringValue().to_string(),
                |editor| editor.string().to_string(),
            )
        };
        self.clear();
        value
    }

    pub fn focus(&self) -> bool {
        if self.field.isHidden() || !self.field.isEditable() {
            return false;
        }
        let Some(window) = self.field.window().filter(|window| window.isVisible()) else {
            return false;
        };
        window.makeKeyWindow();
        window.makeFirstResponder(Some(&self.field))
    }

    fn clear(&self) {
        if let Some(editor) = self.field.currentEditor() {
            editor.setString(ns_string!(""));
            self.field.abortEditing();
        }
        self.field.setStringValue(ns_string!(""));
    }
}

impl Drop for ApiKeyField {
    fn drop(&mut self) {
        self.clear();
    }
}
