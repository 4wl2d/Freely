use freely_desktop::grok_build::{DesktopGrokBuild, DesktopGrokBuildError};
use freely_desktop::windows_session::MeetingAnswers;
use freely_llm::{GrokBuildError, SharedRequestBudget};
use freely_storage::DesktopSettings;
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use uuid::Uuid;
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_SHARE_READ, FILE_SHARE_WRITE,
};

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

#[derive(Debug, thiserror::Error)]
#[error("The meeting ended, but its temporary Grok Build files could not be removed.")]
pub(super) struct GrokCleanupFailed;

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

/// A directory dedicated to one exact meeting Job. The CLI creates its
/// owner-only request directories inside it. The panel retires the workspace
/// after the Job empties, including forced retirement.
pub(super) struct GrokWorkspace {
    id: Uuid,
    path: PathBuf,
    _root: File,
}

impl GrokWorkspace {
    pub(super) fn create(directory: &Path) -> io::Result<Self> {
        let root = directory.join("GrokRuns");
        match fs::create_dir(&root) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        // Omitting share-delete keeps the checked parent at this path until
        // the owner has retired the meeting and removed its workspace.
        let root = OpenOptions::new()
            .read(true)
            .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
            .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0)
            .open(root)?;
        verify_directory_metadata(&root.metadata()?)?;
        let id = Uuid::new_v4();
        let path = workspace_path(directory, id);
        fs::create_dir(&path)?;
        Ok(Self {
            id,
            path,
            _root: root,
        })
    }

    pub(super) fn id(&self) -> Uuid {
        self.id
    }

    pub(super) fn remove(self) -> Result<(), GrokCleanupFailed> {
        self.remove_files().map_err(|_| {
            tracing::warn!("Could not remove the temporary Grok Build meeting workspace.");
            GrokCleanupFailed
        })
    }

    fn remove_files(self) -> io::Result<()> {
        let root = self.path.parent().ok_or(io::ErrorKind::InvalidData)?;
        for path in [root, &self.path] {
            match verify_directory(path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(error) => return Err(error),
            }
        }
        match fs::remove_dir_all(self.path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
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
        assert_eq!(first.path, workspace_path(directory.path(), first.id()));
        assert_ne!(first.id(), second.id());
        assert!(freely_storage::export_destination_is_managed(
            directory.path(),
            &first.path.join("meeting.md"),
        )
        .unwrap());
        fs::write(first.path.join("request.json"), "fixture").unwrap();
        let removed = first.path.clone();
        first.remove().unwrap();
        assert!(!removed.exists());
        assert!(second.path.is_dir());
    }
}
