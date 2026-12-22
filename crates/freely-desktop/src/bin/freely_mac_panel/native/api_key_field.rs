use super::provider_fields::text_of;
use objc2::rc::Retained;
use objc2_app_kit::{NSAccessibility, NSSecureTextField, NSSecureTextFieldCell, NSTextField};
use objc2_foundation::{ns_string, MainThreadMarker, NSString};

pub struct ApiKeyField {
    field: Retained<NSSecureTextField>,
}

impl ApiKeyField {
    /// The field is hidden until its row shows it.
    pub fn install(mtm: MainThreadMarker) -> Self {
        let field = NSSecureTextField::new(mtm);
        field.setEditable(true);
        field.setSelectable(true);
        if let Some(cell) = field.cell() {
            cell.setAllowsUndo(false);
            if let Ok(secure_cell) = cell.downcast::<NSSecureTextFieldCell>() {
                secure_cell.setEchosBullets(true);
            }
        }
        field.setAccessibilityLabel(Some(ns_string!("API key")));
        field.setHidden(true);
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
        !self.field.isHidden() && text_of(&self.field).length() > 0
    }

    /// Returns the user's pending input and clears both the active edit and the committed value.
    pub fn read_and_clear(&self) -> String {
        let value = if self.field.isHidden() {
            String::new()
        } else {
            text_of(&self.field).to_string()
        };
        self.clear();
        value
    }

    /// Forgets what was typed.
    pub fn clear(&self) {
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
