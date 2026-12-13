#[cfg(any(target_os = "macos", target_os = "windows"))]
pub mod action_menu;
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub mod answer_actions;
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub mod answer_preferences;
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub mod chatgpt_plan;
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub mod cloud_speech;
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub mod custom_answer;
#[cfg(any(target_os = "windows", test))]
#[doc(hidden)]
pub mod export_file;
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub mod grok_build;
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub mod local_speech;
#[cfg(target_os = "macos")]
pub mod macos_diagnostics;
#[cfg(target_os = "macos")]
pub mod macos_export;
#[cfg(target_os = "macos")]
pub mod macos_model;
#[cfg(target_os = "macos")]
pub mod macos_question_input;
#[cfg(target_os = "macos")]
pub mod macos_screen_context;
#[cfg(target_os = "macos")]
pub mod macos_status_item;
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub mod meeting_export;
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub mod pending_settings;
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub mod profiles;
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub mod scene_trace;
#[cfg(any(target_os = "macos", target_os = "windows"))]
#[doc(hidden)]
pub mod session_wire;
pub mod updates;
#[cfg(target_os = "windows")]
pub mod windows_screen_context;
#[cfg(target_os = "windows")]
pub mod windows_session;
