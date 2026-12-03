pub(super) use super::grok_workspace::{GrokCleanupFailed, GrokWorkspace};
use freely_desktop::grok_build::{DesktopGrokBuild, DesktopGrokBuildError};
use freely_desktop::windows_session::MeetingAnswers;
use freely_llm::{GrokBuildError, SharedRequestBudget};
use freely_storage::DesktopSettings;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use uuid::Uuid;
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub(super) enum GrokStartFailure {
    #[error("Install the official Grok Build helper and reconnect it before starting.")]
    NotInstalled,
    #[error("Sign in to the Freely Grok Build account again before starting.")]
    SignInRequired,
    #[error("The Grok Build subscription no longer offers the selected model.")]
    ModelUnavailable,
    #[error("The Windows meeting settings changed. Review them and start again.")]
    SettingsChanged,
    #[error("Could not verify the selected Grok Build subscription. Reconnect and try again.")]
    Unavailable,
}

impl From<DesktopGrokBuildError> for GrokStartFailure {
    fn from(error: DesktopGrokBuildError) -> Self {
        match error {
            DesktopGrokBuildError::Connection(GrokBuildError::NotInstalled) => Self::NotInstalled,
            DesktopGrokBuildError::Connection(
                GrokBuildError::SignInRequired | GrokBuildError::SignInFailed,
            ) => Self::SignInRequired,
            DesktopGrokBuildError::Connection(GrokBuildError::ModelUnavailable) => {
                Self::ModelUnavailable
            }
            DesktopGrokBuildError::SelectionChanged => Self::SettingsChanged,
            _ => Self::Unavailable,
        }
    }
}

fn workspace_path(directory: &Path, id: Uuid) -> PathBuf {
    directory.join("GrokRuns").join(id.to_string())
}

fn verify_directory(path: &Path) -> io::Result<()> {
    verify_directory_metadata(&fs::symlink_metadata(path)?)
}

fn verify_directory_metadata(metadata: &fs::Metadata) -> io::Result<()> {
    if metadata.is_dir() && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0 {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Expected a regular Grok Build workspace directory.",
        ))
    }
}

pub(super) async fn bind(
    directory: &Path,
    settings: &DesktopSettings,
    workspace: Uuid,
) -> Result<MeetingAnswers, GrokStartFailure> {
    let selection = settings
        .grok_build_answer
        .as_ref()
        .ok_or(GrokStartFailure::SettingsChanged)?;
    let workspace = workspace_path(directory, workspace);
    let root = directory.join("GrokRuns");
    verify_directory(&root).map_err(|_| GrokStartFailure::Unavailable)?;
    verify_directory(&workspace).map_err(|_| GrokStartFailure::Unavailable)?;
    let client = DesktopGrokBuild::installed_with_owned_workspace(directory.to_owned(), workspace)?;
    let budget = Arc::<SharedRequestBudget>::default();
    let provider = client
        .bind_selected_provider_with_preferences(
            selection,
            &settings.preferences.ai,
            Arc::clone(&budget),
        )
        .await?;
    Ok(MeetingAnswers::GrokBuild {
        provider: Arc::new(provider),
        budget,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retirement_removes_only_the_owned_meeting_workspace() {
        let directory = tempfile::tempdir().unwrap();
        let first = GrokWorkspace::create(directory.path()).unwrap();
        let second = GrokWorkspace::create(directory.path()).unwrap();
        let first_path = workspace_path(directory.path(), first.id());
        let second_path = workspace_path(directory.path(), second.id());
        assert_ne!(first.id(), second.id());
        assert!(freely_storage::export_destination_is_managed(
            directory.path(),
            &first_path.join("meeting.md"),
        )
        .unwrap());
        fs::write(first_path.join("request.json"), "fixture").unwrap();
        first.remove().unwrap();
        assert!(!first_path.exists());
        assert!(second_path.is_dir());
    }
}
