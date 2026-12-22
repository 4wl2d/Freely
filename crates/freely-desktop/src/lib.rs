//! Shared desktop components and native process adapters.
//!
//! Both products depend on the same meeting coordinator in `freely-app`.
//! The macOS entry points are the launcher, host, panel and session binaries.
//! Windows dispatches process roles from `main.rs` and `windows_app`.
//!
//! Keep the module imports used by those binaries stable while grouping the
//! implementation by responsibility.

#[cfg(any(target_os = "macos", target_os = "windows"))]
mod connections;
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub use connections::{
    answer_check, chatgpt_plan, cloud_speech, custom_answer, grok_build, local_speech,
    official_page,
};

#[cfg(any(target_os = "macos", target_os = "windows"))]
mod ui;
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub use ui::{
    action_menu, answer_actions, answer_preferences, answer_text, audio_actions, backdrop, ending,
    horizon, icons, kit, model_list, onboarding, page, profiles, prose, quick_actions, text_room,
    theme,
};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::{
    diagnostics as macos_diagnostics, export as macos_export, model as macos_model,
    question_input as macos_question_input, screen_context as macos_screen_context,
    status_item as macos_status_item,
};

#[cfg(any(target_os = "windows", test))]
mod windows;
#[cfg(any(target_os = "windows", test))]
#[doc(hidden)]
pub use windows::export_file;
#[cfg(any(target_os = "windows", all(test, target_os = "macos")))]
pub use windows::onboarding as windows_onboarding;
#[cfg(any(target_os = "windows", all(test, target_os = "macos")))]
pub use windows::screen_context as windows_screen_context;
#[cfg(target_os = "windows")]
pub use windows::session as windows_session;

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub mod clock;
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub mod meeting_export;
pub mod panel_snap;
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub mod pending_settings;
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub mod scene_trace;
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub mod screen_context;
#[cfg(any(target_os = "macos", target_os = "windows"))]
#[doc(hidden)]
pub mod session_wire;
pub mod updates;
