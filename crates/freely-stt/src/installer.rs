//! Pinned model installation and admission.
//!
//! The transaction owns a per-installer guard and a cross-process lock from
//! staging through publication. `manifest` validates identities and paths,
//! `storage` handles filesystem checks, `download` transfers bytes,
//! `verification` hashes them and `publication` handles replacement and recovery.

mod download;
mod manifest;
mod publication;
mod storage;
#[cfg(test)]
mod tests;
mod verification;

pub use manifest::{ModelManifest, ModelManifestFile};

use download::FileTransfer;
use parking_lot::Mutex;
use publication::{lock_verified_installation, publish_directory, recover_interrupted_publication};
use sha2::{Digest, Sha256};
use std::fs;
use std::future::Future;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use storage::{
    default_disk_capacity, existing_directory, installation_lock, remove_interrupted_staging,
    resume_file_size, validate_resumable_stage, LockMode,
};
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ModelInstallError {
    #[error("The pinned model manifest is invalid. Reinstall the application.")]
    InvalidManifest,
    #[error("The model needs {required} bytes of free disk space, including verification space. Free space and retry.")]
    InsufficientSpace { required: u64 },
    #[error("The model download failed. Check the connection and retry. The verified model was preserved.")]
    DownloadFailed,
    #[error("The model download has an unexpected size. Retry installation.")]
    SizeMismatch,
    #[error("Model verification found corrupt data. Use Repair model before starting a session.")]
    ChecksumMismatch,
    #[error("Download and verify the local speech model in Audio / STT settings.")]
    NotInstalled,
    #[error("A model installation is already in progress. Cancel or wait for it to finish.")]
    Busy,
    #[error("The verified model could not be published. The previous model was preserved. Check storage access and retry.")]
    PublicationFailed,
    #[error("The installed model contains an unexpected symbolic link or file type. Remove it and reinstall the pinned model.")]
    UnsafeFile,
    #[error("The model directory is unavailable. Check storage permissions and free disk space.")]
    StorageUnavailable,
    #[error("Model installation was cancelled.")]
    Cancelled,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModelInstallProgress {
    pub phase: String,
    pub completed_bytes: u64,
    pub total_bytes: u64,
}

impl ModelInstallProgress {
    pub fn fraction(&self) -> f64 {
        if self.total_bytes == 0 {
            0.0
        } else {
            ((self.completed_bytes as f64) / (self.total_bytes as f64)).min(1.0)
        }
    }
}

pub type CapacityFn = Arc<dyn Fn(&Path) -> Result<u64, ModelInstallError> + Send + Sync>;
pub type FetchFileFn = Arc<
    dyn Fn(
            ModelManifestFile,
            PathBuf,
            Arc<AtomicBool>,
        ) -> Pin<Box<dyn Future<Output = Result<(), ModelInstallError>> + Send>>
        + Send
        + Sync,
>;

pub struct ModelInstaller {
    pub root: PathBuf,
    pub manifest: ModelManifest,
    available_capacity: CapacityFn,
    fetch_file: Option<FetchFileFn>,
    active_bytes: AtomicU64,
    progress: Mutex<ModelInstallProgress>,
    operation: tokio::sync::Mutex<()>,
}

// Dropping the install future while it is waiting on a network request must
// also leave a terminal progress snapshot for callers that still hold the installer.
enum InstallOutcome {
    Cancelled,
    Failed,
    Verified,
}

struct InstallProgress<'a> {
    installer: &'a ModelInstaller,
    outcome: InstallOutcome,
}

impl Drop for InstallProgress<'_> {
    fn drop(&mut self) {
        let (phase, completed) = match self.outcome {
            InstallOutcome::Verified => ("Verified", self.installer.manifest.bytes),
            InstallOutcome::Failed => (
                "Installation failed",
                self.installer.progress().completed_bytes,
            ),
            InstallOutcome::Cancelled => ("Cancelled", self.installer.progress().completed_bytes),
        };
        self.installer.set_progress(phase, completed);
    }
}

struct StagingDirectory {
    path: PathBuf,
    remove_on_drop: bool,
}

impl Drop for StagingDirectory {
    fn drop(&mut self) {
        // After a macOS swap this also deletes the replaced directory.
        if self.remove_on_drop {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

impl ModelInstaller {
    pub fn new(
        root: impl Into<PathBuf>,
        manifest: ModelManifest,
    ) -> Result<Self, ModelInstallError> {
        Self::with_hooks(root, manifest, Arc::new(default_disk_capacity), None)
    }

    pub fn with_hooks(
        root: impl Into<PathBuf>,
        manifest: ModelManifest,
        available_capacity: CapacityFn,
        fetch_file: Option<FetchFileFn>,
    ) -> Result<Self, ModelInstallError> {
        manifest.validate()?;
        let total = manifest.bytes;
        Ok(Self {
            root: root.into(),
            manifest,
            available_capacity,
            fetch_file,
            active_bytes: AtomicU64::new(0),
            progress: Mutex::new(ModelInstallProgress {
                phase: "Not installed".to_string(),
                completed_bytes: 0,
                total_bytes: total,
            }),
            operation: tokio::sync::Mutex::new(()),
        })
    }

    pub fn installation_path(&self) -> PathBuf {
        self.root
            .join(format!("{}-{}", self.manifest.id, self.manifest.revision))
    }

    pub fn progress(&self) -> ModelInstallProgress {
        let progress = self.progress.lock();
        ModelInstallProgress {
            phase: progress.phase.clone(),
            completed_bytes: progress
                .completed_bytes
                .saturating_add(self.active_bytes.load(Ordering::Relaxed)),
            total_bytes: self.manifest.bytes,
        }
    }

    fn set_progress(&self, phase: &str, completed_bytes: u64) {
        let mut progress = self.progress.lock();
        self.active_bytes.store(0, Ordering::Relaxed);
        *progress = ModelInstallProgress {
            phase: phase.to_string(),
            completed_bytes,
            total_bytes: self.manifest.bytes,
        };
    }

    /// Rehash pinned assets whenever a new engine loads. A prior progress
    /// snapshot or a marker file can never authorize loading changed bytes.
    pub fn verified_installation(&self, cancel: &AtomicBool) -> Result<PathBuf, ModelInstallError> {
        let _operation = self
            .operation
            .try_lock()
            .map_err(|_| ModelInstallError::Busy)?;
        let result = self.check_installation(cancel);
        match result {
            Ok(_) => self.set_progress("Verified", self.manifest.bytes),
            Err(ModelInstallError::NotInstalled) => self.set_progress("Not installed", 0),
            Err(ModelInstallError::Busy | ModelInstallError::Cancelled) => {}
            Err(_) => self.set_progress("Verification failed", 0),
        }
        result
    }

    fn check_installation(&self, cancel: &AtomicBool) -> Result<PathBuf, ModelInstallError> {
        self.manifest.validate()?;
        if !existing_directory(&self.root)? {
            return Err(ModelInstallError::NotInstalled);
        }
        let target = self.installation_path();
        let _lock = lock_verified_installation(&self.root, &target, &self.manifest, cancel)?;
        Ok(target)
    }

    /// Stages and verifies every model file before publishing under the cross-process lock.
    /// Retains the pinned download on interruption so another attempt can continue.
    pub async fn install(&self, cancel: Arc<AtomicBool>) -> Result<PathBuf, ModelInstallError> {
        self.install_with_url(cancel, |file| file.url.clone()).await
    }

    async fn install_with_url(
        &self,
        cancel: Arc<AtomicBool>,
        download_url: impl Fn(&ModelManifestFile) -> String,
    ) -> Result<PathBuf, ModelInstallError> {
        self.manifest.validate()?;
        if cancel.load(Ordering::Acquire) {
            return Err(ModelInstallError::Cancelled);
        }
        let _operation = self
            .operation
            .try_lock()
            .map_err(|_| ModelInstallError::Busy)?;
        self.set_progress("Preparing model download", 0);
        let mut progress = InstallProgress {
            installer: self,
            outcome: InstallOutcome::Cancelled,
        };
        let result = self.install_inner(cancel, download_url).await;
        progress.outcome = match result {
            Ok(_) => InstallOutcome::Verified,
            Err(ModelInstallError::Cancelled) => InstallOutcome::Cancelled,
            Err(_) => InstallOutcome::Failed,
        };
        result
    }

    async fn install_inner(
        &self,
        cancel: Arc<AtomicBool>,
        download_url: impl Fn(&ModelManifestFile) -> String,
    ) -> Result<PathBuf, ModelInstallError> {
        fs::create_dir_all(&self.root).map_err(|_| ModelInstallError::StorageUnavailable)?;
        if !existing_directory(&self.root)? {
            return Err(ModelInstallError::StorageUnavailable);
        }
        let _lock = installation_lock(&self.root, LockMode::Exclusive)?;
        let target = self.installation_path();
        if recover_interrupted_publication(&target, &self.manifest, &cancel)? {
            return Ok(target);
        }
        remove_interrupted_staging(&self.root)?;

        let transfer = FileTransfer::new(self, &cancel)?;
        let mut staging = self.prepare_stage(transfer.can_resume())?;
        let mut completed = 0;
        for file in &self.manifest.files {
            transfer
                .stage_file(&staging.path, file, completed, &download_url)
                .await?;
            completed += file.size;
        }
        if transfer.can_resume() {
            validate_resumable_stage(&staging.path, &self.manifest)?;
        }
        if cancel.load(Ordering::Acquire) {
            return Err(ModelInstallError::Cancelled);
        }
        publish_directory(&staging.path, &target)?;
        staging.remove_on_drop = true;
        Ok(target)
    }

    fn prepare_stage(&self, resumable: bool) -> Result<StagingDirectory, ModelInstallError> {
        let path = if resumable {
            self.resume_directory()?
        } else {
            self.root.join(format!(".install-{}", Uuid::new_v4()))
        };
        let staging = StagingDirectory {
            path,
            remove_on_drop: !resumable,
        };
        let mut retained = 0;
        if existing_directory(&staging.path)? {
            validate_resumable_stage(&staging.path, &self.manifest)?;
            for file in &self.manifest.files {
                let destination = staging.path.join(&file.path);
                retained += resume_file_size(&destination, file.size)?;
            }
        }
        let capacity = (self.available_capacity)(&self.root)?;
        let required = self
            .manifest
            .bytes
            .saturating_mul(2)
            .saturating_add(256 * 1_024 * 1_024)
            .saturating_sub(retained);
        if capacity < required {
            return Err(ModelInstallError::InsufficientSpace { required });
        }

        if !existing_directory(&staging.path)? {
            fs::create_dir(&staging.path).map_err(|_| ModelInstallError::StorageUnavailable)?;
        }
        Ok(staging)
    }

    fn resume_directory(&self) -> Result<PathBuf, ModelInstallError> {
        let manifest =
            serde_json::to_vec(&self.manifest).map_err(|_| ModelInstallError::InvalidManifest)?;
        let fingerprint = hex_lower(&Sha256::digest(manifest));
        Ok(self.root.join(format!(".download-{fingerprint}")))
    }

    pub fn remove_installed_model(&self) -> Result<(), ModelInstallError> {
        self.manifest.validate()?;
        let _operation = self
            .operation
            .try_lock()
            .map_err(|_| ModelInstallError::Busy)?;
        if !existing_directory(&self.root)? {
            self.set_progress("Not installed", 0);
            return Ok(());
        }
        let _lock = installation_lock(&self.root, LockMode::Exclusive)?;
        let target = self.installation_path();
        let installed = existing_directory(&target)?;
        #[cfg(not(target_os = "macos"))]
        {
            let backup = publication::previous_installation(&target)?;
            if existing_directory(&backup)? {
                fs::remove_dir_all(backup).map_err(|_| ModelInstallError::StorageUnavailable)?;
            }
        }
        remove_interrupted_staging(&self.root)?;
        let resume = self.resume_directory()?;
        if existing_directory(&resume)? {
            fs::remove_dir_all(resume).map_err(|_| ModelInstallError::StorageUnavailable)?;
        }
        if installed {
            fs::remove_dir_all(&target).map_err(|_| ModelInstallError::StorageUnavailable)?;
        }
        // Older desktop versions used a pointer alongside the verified directory.
        let pointer = self.root.join("active-model");
        match fs::remove_file(&pointer) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(_) => return Err(ModelInstallError::StorageUnavailable),
        }
        self.set_progress("Not installed", 0);
        Ok(())
    }
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}
