use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::{self, File, Metadata, OpenOptions, TryLockError};
use std::future::Future;
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use thiserror::Error;
use url::Url;
use uuid::Uuid;

#[cfg(test)]
mod tests;

const MAX_MANIFEST_BYTES: u64 = 4 * 1_024 * 1_024 * 1_024; // 4 GiB
const HASH_CHUNK_BYTES: usize = 256 * 1_024; // 256 KiB

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelManifestFile {
    pub path: String,
    pub url: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelManifest {
    pub schema_version: u32,
    pub id: String,
    pub name: String,
    pub repository: String,
    pub revision: String,
    pub adapter: String,
    pub adapter_version: String,
    pub license: String,
    #[serde(rename = "licenseURL")]
    pub license_url: String,
    pub bytes: u64,
    pub files: Vec<ModelManifestFile>,
}

impl ModelManifest {
    pub fn from_json_bytes(bytes: &[u8]) -> Result<Self, ModelInstallError> {
        let m: Self =
            serde_json::from_slice(bytes).map_err(|_| ModelInstallError::InvalidManifest)?;
        m.validate()?;
        Ok(m)
    }

    pub fn validate(&self) -> Result<(), ModelInstallError> {
        let is_hex = |c: char| c.is_ascii_hexdigit();
        let is_safe = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');

        let repo_parts: Vec<&str> = self.repository.split('/').collect();
        if self.schema_version != 1
            || self.files.is_empty()
            || self.files.len() > 128
            || self.id.is_empty()
            || self.id.len() > 128
            || !self.id.chars().all(|c| is_safe(c) && c != '.')
            || repo_parts.len() != 2
            || !repo_parts
                .iter()
                .all(|p| !p.is_empty() && p.chars().all(is_safe) && *p != "." && *p != "..")
            || self.revision.len() != 40
            || !self.revision.chars().all(is_hex)
            || self.bytes == 0
            || self.bytes > MAX_MANIFEST_BYTES
        {
            return Err(ModelInstallError::InvalidManifest);
        }

        let unique_paths: HashSet<String> = self
            .files
            .iter()
            .map(|file| file.path.to_ascii_lowercase())
            .collect();
        if unique_paths.len() != self.files.len() {
            return Err(ModelInstallError::InvalidManifest);
        }

        let mut sum: u64 = 0;
        for file in &self.files {
            if !valid_model_path(&file.path) {
                return Err(ModelInstallError::InvalidManifest);
            }
            let normalized = file.path.to_ascii_lowercase();
            for (index, _) in normalized.match_indices('/') {
                if unique_paths.contains(&normalized[..index]) {
                    return Err(ModelInstallError::InvalidManifest);
                }
            }
            let parsed = Url::parse(&file.url).map_err(|_| ModelInstallError::InvalidManifest)?;
            let expected_path = format!(
                "/{}/resolve/{}/{}",
                self.repository, self.revision, file.path
            );
            if parsed.scheme() != "https"
                || parsed.host_str() != Some("huggingface.co")
                || !parsed.username().is_empty()
                || parsed.password().is_some()
                || parsed.port().is_some()
                || parsed.query().is_some()
                || parsed.fragment().is_some()
                || parsed.path() != expected_path
                || file.size == 0
                || file.size > self.bytes
                || file.sha256.len() != 64
                || !file.sha256.chars().all(is_hex)
            {
                return Err(ModelInstallError::InvalidManifest);
            }
            sum = sum
                .checked_add(file.size)
                .ok_or(ModelInstallError::InvalidManifest)?;
        }
        if sum != self.bytes {
            return Err(ModelInstallError::InvalidManifest);
        }
        Ok(())
    }
}

fn valid_model_path(path: &str) -> bool {
    path.len() <= 2_048
        && path.split('/').all(|component| {
            if component.is_empty()
                || component.ends_with([' ', '.'])
                || component.chars().any(|c| {
                    c.is_control()
                        || matches!(c, '<' | '>' | ':' | '"' | '\\' | '|' | '?' | '*' | '%')
                })
            {
                return false;
            }
            let base = component.split('.').next().unwrap_or_default();
            let base = base.trim_end().to_ascii_uppercase();
            !matches!(
                base.as_str(),
                "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
            ) && !["COM", "LPT"].into_iter().any(|prefix| {
                base.strip_prefix(prefix)
                    .is_some_and(|suffix| matches!(suffix.as_bytes(), [b'1'..=b'9']))
            })
        })
}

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

struct InstallationLock(File);

impl Drop for InstallationLock {
    fn drop(&mut self) {
        // A concurrent fork can keep the same open-file description alive
        // until exec, even with CLOEXEC. Release the lock at the owner boundary.
        let _ = self.0.unlock();
    }
}

/// On macOS this uses the same flock as the Swift installer. Windows uses LockFileEx.
fn installation_lock(root: &Path, exclusive: bool) -> Result<InstallationLock, ModelInstallError> {
    let handle = nofollow_options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(root.join(".install.lock"))
        .map_err(|_| ModelInstallError::StorageUnavailable)?;
    regular_file_metadata(&handle)?;
    let result = if exclusive {
        handle.try_lock()
    } else {
        handle.try_lock_shared()
    };
    result.map_err(|error| match error {
        TryLockError::WouldBlock => ModelInstallError::Busy,
        TryLockError::Error(_) => ModelInstallError::StorageUnavailable,
    })?;
    Ok(InstallationLock(handle))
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

struct InstallProgress<'a> {
    installer: &'a ModelInstaller,
    phase: &'static str,
}

impl Drop for InstallProgress<'_> {
    fn drop(&mut self) {
        let completed = if self.phase == "Verified" {
            self.installer.manifest.bytes
        } else {
            self.installer.progress().completed_bytes
        };
        self.installer.set_progress(self.phase, completed);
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

    /// Verifies hashes every time assets are admitted to a new loaded engine. No trust in marker files.
    pub fn verified_installation(&self, cancel: &AtomicBool) -> Result<PathBuf, ModelInstallError> {
        self.manifest.validate()?;
        let _operation = self
            .operation
            .try_lock()
            .map_err(|_| ModelInstallError::Busy)?;
        if !existing_directory(&self.root)? {
            return Err(ModelInstallError::NotInstalled);
        }
        let target = self.installation_path();
        let _lock = lock_verified_installation(&self.root, &target, &self.manifest, cancel)?;
        self.set_progress("Verified", self.manifest.bytes);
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
            phase: "Cancelled",
        };
        let result = self.install_inner(cancel, download_url).await;
        progress.phase = match result {
            Ok(_) => "Verified",
            Err(ModelInstallError::Cancelled) => "Cancelled",
            Err(_) => "Installation failed",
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
        let _lock = installation_lock(&self.root, true)?;
        let target = self.installation_path();
        if recover_interrupted_publication(&target, &self.manifest, &cancel)? {
            self.set_progress("Verified", self.manifest.bytes);
            return Ok(target);
        }
        Self::remove_interrupted_staging(&self.root)?;

        let client = self
            .fetch_file
            .is_none()
            .then(model_http_client)
            .transpose()?;
        let mut staging = if client.is_some() {
            StagingDirectory {
                path: self.resume_directory()?,
                remove_on_drop: false,
            }
        } else {
            StagingDirectory {
                path: self.root.join(format!(".install-{}", Uuid::new_v4())),
                remove_on_drop: true,
            }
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

        let mut completed = 0;
        for file in &self.manifest.files {
            if cancel.load(Ordering::Acquire) {
                return Err(ModelInstallError::Cancelled);
            }
            let destination = staging.path.join(&file.path);
            check_model_file_parents(&staging.path, &file.path, true)?;
            for attempt in 0..=1 {
                let offset = if client.is_some() {
                    resume_file_size(&destination, file.size)?
                } else {
                    0
                };
                self.set_progress("Downloading model", completed);
                self.active_bytes.store(offset, Ordering::Relaxed);
                let download = async {
                    match (&self.fetch_file, &client) {
                        (Some(custom_fetch), _) => {
                            custom_fetch(file.clone(), destination.clone(), Arc::clone(&cancel))
                                .await
                        }
                        (_, Some(client)) if offset < file.size => {
                            download_file(
                                client,
                                &download_url(file),
                                file.size,
                                offset,
                                &destination,
                                &self.active_bytes,
                                &cancel,
                            )
                            .await
                        }
                        _ => Ok(()),
                    }
                };
                tokio::select! {
                    biased;
                    _ = wait_for_cancellation(&cancel) => return Err(ModelInstallError::Cancelled),
                    result = download => result?,
                }
                self.set_progress("Verifying model", completed + file.size);
                check_model_file_parents(&staging.path, &file.path, false)?;
                let verified = verify_staged_file(
                    file.clone(),
                    destination.clone(),
                    Arc::clone(&cancel),
                    client.is_some(),
                )
                .await;
                if client.is_some() && matches!(verified, Err(ModelInstallError::ChecksumMismatch))
                {
                    fs::remove_file(&destination)
                        .map_err(|_| ModelInstallError::StorageUnavailable)?;
                    self.set_progress("Downloading model", completed);
                    if attempt == 0 && offset > 0 {
                        continue;
                    }
                }
                verified?;
                break;
            }
            completed += file.size;
        }
        if cancel.load(Ordering::Acquire) {
            return Err(ModelInstallError::Cancelled);
        }
        if client.is_some() {
            validate_resumable_stage(&staging.path, &self.manifest)?;
        }
        publish_directory(&staging.path, &target)?;
        staging.remove_on_drop = true;
        Ok(target)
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
            return Ok(());
        }
        let _lock = installation_lock(&self.root, true)?;
        let target = self.installation_path();
        let installed = existing_directory(&target)?;
        #[cfg(not(target_os = "macos"))]
        {
            let backup = previous_installation(&target)?;
            if existing_directory(&backup)? {
                fs::remove_dir_all(backup).map_err(|_| ModelInstallError::StorageUnavailable)?;
            }
        }
        Self::remove_interrupted_staging(&self.root)?;
        let resume = self.resume_directory()?;
        if existing_directory(&resume)? {
            fs::remove_dir_all(resume).map_err(|_| ModelInstallError::StorageUnavailable)?;
        }
        if installed {
            fs::remove_dir_all(&target).map_err(|_| ModelInstallError::StorageUnavailable)?;
        }
        let pointer = self.root.join("active-model");
        match fs::remove_file(&pointer) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(_) => return Err(ModelInstallError::StorageUnavailable),
        }
        self.set_progress("Not installed", 0);
        Ok(())
    }

    pub fn verify_directory(
        directory: &Path,
        manifest: &ModelManifest,
        cancel: &AtomicBool,
    ) -> Result<(), ModelInstallError> {
        manifest.validate()?;
        if !existing_directory(directory)? {
            return Err(ModelInstallError::UnsafeFile);
        }
        for file in &manifest.files {
            if cancel.load(Ordering::Acquire) {
                return Err(ModelInstallError::Cancelled);
            }
            check_model_file_parents(directory, &file.path, false)?;
            Self::verify_file(file, &directory.join(&file.path), cancel)?;
        }
        Ok(())
    }

    pub fn verify_file(
        file: &ModelManifestFile,
        path: &Path,
        cancel: &AtomicBool,
    ) -> Result<(), ModelInstallError> {
        Self::verify_file_contents(file, path, false, || cancel.load(Ordering::Acquire))
    }

    fn verify_file_contents(
        file: &ModelManifestFile,
        path: &Path,
        sync_download: bool,
        cancelled: impl Fn() -> bool,
    ) -> Result<(), ModelInstallError> {
        if cancelled() {
            return Err(ModelInstallError::Cancelled);
        }
        let mut handle = nofollow_options()
            .read(true)
            .write(sync_download)
            .open(path)
            .map_err(|_| ModelInstallError::UnsafeFile)?;
        let meta = if sync_download {
            resume_file_metadata(&handle)?
        } else {
            regular_file_metadata(&handle)?
        };
        if meta.len() != file.size {
            return Err(ModelInstallError::SizeMismatch);
        }

        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; HASH_CHUNK_BYTES];
        let mut read_total: u64 = 0;
        loop {
            if cancelled() {
                return Err(ModelInstallError::Cancelled);
            }
            let n = handle
                .read(&mut buf)
                .map_err(|_| ModelInstallError::StorageUnavailable)?;
            if n == 0 {
                break;
            }
            read_total = read_total.saturating_add(n as u64);
            if read_total > file.size {
                return Err(ModelInstallError::SizeMismatch);
            }
            hasher.update(&buf[..n]);
        }
        if read_total != file.size {
            return Err(ModelInstallError::SizeMismatch);
        }
        let digest = hex_lower(&hasher.finalize());
        if digest != file.sha256.to_ascii_lowercase() {
            return Err(ModelInstallError::ChecksumMismatch);
        }
        if sync_download {
            handle
                .sync_all()
                .map_err(|_| ModelInstallError::StorageUnavailable)?;
        }
        Ok(())
    }

    fn remove_interrupted_staging(root: &Path) -> Result<(), ModelInstallError> {
        for entry in fs::read_dir(root).map_err(|_| ModelInstallError::StorageUnavailable)? {
            let entry = entry.map_err(|_| ModelInstallError::StorageUnavailable)?;
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            if name_str
                .strip_prefix(".install-")
                .is_some_and(|id| Uuid::parse_str(id).is_ok())
                && existing_directory(&entry.path())?
            {
                fs::remove_dir_all(entry.path())
                    .map_err(|_| ModelInstallError::StorageUnavailable)?;
            }
        }
        Ok(())
    }
}

async fn wait_for_cancellation(cancel: &AtomicBool) {
    while !cancel.load(Ordering::Acquire) {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn verify_staged_file(
    file: ModelManifestFile,
    path: PathBuf,
    cancel: Arc<AtomicBool>,
    sync_download: bool,
) -> Result<(), ModelInstallError> {
    struct CancelOnDrop(Arc<AtomicBool>);
    impl Drop for CancelOnDrop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }
    let guard = CancelOnDrop(Arc::new(AtomicBool::new(false)));
    let dropped = Arc::clone(&guard.0);
    tokio::task::spawn_blocking(move || {
        ModelInstaller::verify_file_contents(&file, &path, sync_download, || {
            dropped.load(Ordering::Acquire) || cancel.load(Ordering::Acquire)
        })
    })
    .await
    .map_err(|_| ModelInstallError::StorageUnavailable)?
}

fn nofollow_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .mode(0o600);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    options
}

fn is_link(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

fn regular_file_metadata(handle: &File) -> Result<Metadata, ModelInstallError> {
    let metadata = handle
        .metadata()
        .map_err(|_| ModelInstallError::UnsafeFile)?;
    if !metadata.is_file() || is_link(&metadata) {
        return Err(ModelInstallError::UnsafeFile);
    }
    Ok(metadata)
}

fn resume_file_metadata(handle: &File) -> Result<Metadata, ModelInstallError> {
    let metadata = regular_file_metadata(handle)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() != 1 {
            return Err(ModelInstallError::UnsafeFile);
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
        };
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        let valid = unsafe { GetFileInformationByHandle(handle.as_raw_handle(), &mut info) };
        if valid == 0 || info.nNumberOfLinks != 1 {
            return Err(ModelInstallError::UnsafeFile);
        }
    }
    Ok(metadata)
}

fn resume_file_size(path: &Path, expected_size: u64) -> Result<u64, ModelInstallError> {
    let handle = match nofollow_options().read(true).open(path) {
        Ok(handle) => handle,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(0),
        Err(_) => return Err(ModelInstallError::UnsafeFile),
    };
    let size = resume_file_metadata(&handle)?.len();
    if size <= expected_size {
        return Ok(size);
    }
    drop(handle);
    fs::remove_file(path).map_err(|_| ModelInstallError::StorageUnavailable)?;
    Ok(0)
}

fn existing_directory(path: &Path) -> Result<bool, ModelInstallError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() && !is_link(&metadata) => Ok(true),
        Ok(_) => Err(ModelInstallError::UnsafeFile),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(_) => Err(ModelInstallError::StorageUnavailable),
    }
}

fn validate_resumable_stage(
    stage: &Path,
    manifest: &ModelManifest,
) -> Result<(), ModelInstallError> {
    let files: HashSet<PathBuf> = manifest
        .files
        .iter()
        .map(|file| stage.join(&file.path))
        .collect();
    let directories: HashSet<&Path> = files
        .iter()
        .flat_map(|file| file.ancestors().skip(1).take_while(|path| *path != stage))
        .collect();
    let mut pending = vec![stage.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(directory).map_err(|_| ModelInstallError::StorageUnavailable)? {
            let entry = entry.map_err(|_| ModelInstallError::StorageUnavailable)?;
            let path = entry.path();
            let metadata =
                fs::symlink_metadata(&path).map_err(|_| ModelInstallError::StorageUnavailable)?;
            if is_link(&metadata) {
                return Err(ModelInstallError::UnsafeFile);
            }
            if metadata.is_dir() && directories.contains(path.as_path()) {
                pending.push(path);
            } else if !metadata.is_file() || !files.contains(&path) {
                return Err(ModelInstallError::UnsafeFile);
            }
        }
    }
    Ok(())
}

fn check_model_file_parents(
    root: &Path,
    file_path: &str,
    create_missing: bool,
) -> Result<(), ModelInstallError> {
    if !existing_directory(root)? {
        return Err(ModelInstallError::UnsafeFile);
    }
    let Some((parents, _)) = file_path.rsplit_once('/') else {
        return Ok(());
    };
    let mut directory = root.to_path_buf();
    for component in parents.split('/') {
        directory.push(component);
        if !existing_directory(&directory)? {
            if !create_missing {
                return Err(ModelInstallError::UnsafeFile);
            }
            fs::create_dir(&directory).map_err(|_| ModelInstallError::StorageUnavailable)?;
        }
    }
    Ok(())
}

fn lock_verified_installation(
    root: &Path,
    target: &Path,
    manifest: &ModelManifest,
    cancel: &AtomicBool,
) -> Result<InstallationLock, ModelInstallError> {
    let lock = installation_lock(root, false)?;
    let failure = match verify_existing_installation(target, manifest, cancel) {
        Ok(()) => return Ok(lock),
        Err(error) => error,
    };
    #[cfg(not(target_os = "macos"))]
    if can_recover_installation(&failure) && existing_directory(&previous_installation(target)?)? {
        drop(lock);
        let lock = installation_lock(root, true)?;
        if !recover_interrupted_publication(target, manifest, cancel)? {
            verify_existing_installation(target, manifest, cancel)?;
        }
        return Ok(lock);
    }
    Err(failure)
}

fn verify_existing_installation(
    target: &Path,
    manifest: &ModelManifest,
    cancel: &AtomicBool,
) -> Result<(), ModelInstallError> {
    if !existing_directory(target)? {
        return Err(ModelInstallError::NotInstalled);
    }
    ModelInstaller::verify_directory(target, manifest, cancel)
}

#[cfg(any(not(target_os = "macos"), test))]
fn can_recover_installation(error: &ModelInstallError) -> bool {
    matches!(
        error,
        ModelInstallError::NotInstalled
            | ModelInstallError::UnsafeFile
            | ModelInstallError::ChecksumMismatch
            | ModelInstallError::SizeMismatch
    )
}

#[cfg(any(not(target_os = "macos"), test))]
fn previous_installation(target: &Path) -> Result<PathBuf, ModelInstallError> {
    let variant = target
        .file_name()
        .ok_or(ModelInstallError::PublicationFailed)?;
    let mut backup = std::ffi::OsString::from(".previous-");
    backup.push(variant);
    Ok(target.with_file_name(backup))
}

fn recover_interrupted_publication(
    target: &Path,
    manifest: &ModelManifest,
    cancel: &AtomicBool,
) -> Result<bool, ModelInstallError> {
    #[cfg(not(target_os = "macos"))]
    {
        recover_previous_installation(target, manifest, cancel)
    }

    #[cfg(target_os = "macos")]
    {
        let _ = (target, manifest, cancel);
        Ok(false)
    }
}

#[cfg(any(not(target_os = "macos"), test))]
fn recover_previous_installation(
    target: &Path,
    manifest: &ModelManifest,
    cancel: &AtomicBool,
) -> Result<bool, ModelInstallError> {
    let backup = previous_installation(target)?;
    if !existing_directory(&backup)? {
        return Ok(false);
    }
    let replacing = existing_directory(target)?;
    if replacing {
        match ModelInstaller::verify_directory(target, manifest, cancel) {
            Ok(()) => return Ok(false),
            Err(error) if can_recover_installation(&error) => {}
            Err(error) => return Err(error),
        }
    }
    match ModelInstaller::verify_directory(&backup, manifest, cancel) {
        Ok(()) => {}
        Err(error) if can_recover_installation(&error) => return Ok(false),
        Err(error) => return Err(error),
    }
    if cancel.load(Ordering::Acquire) {
        return Err(ModelInstallError::Cancelled);
    }

    if replacing {
        // Preserve both directories until the verified backup is back in place.
        let displaced = target.with_file_name(format!(".install-{}", Uuid::new_v4()));
        fs::rename(target, &displaced).map_err(|_| ModelInstallError::PublicationFailed)?;
        if fs::rename(&backup, target).is_err() {
            let _ = fs::rename(&displaced, target);
            return Err(ModelInstallError::PublicationFailed);
        }
        let _ = fs::remove_dir_all(displaced);
    } else {
        fs::rename(backup, target).map_err(|_| ModelInstallError::PublicationFailed)?;
    }
    Ok(true)
}

fn publish_directory(staging: &Path, target: &Path) -> Result<(), ModelInstallError> {
    let replacing = existing_directory(target)?;

    #[cfg(target_os = "macos")]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let c_staging = CString::new(staging.as_os_str().as_bytes())
            .map_err(|_| ModelInstallError::PublicationFailed)?;
        let c_target = CString::new(target.as_os_str().as_bytes())
            .map_err(|_| ModelInstallError::PublicationFailed)?;
        let flags = if replacing {
            libc::RENAME_SWAP
        } else {
            libc::RENAME_EXCL
        };
        let rc = unsafe {
            libc::renameatx_np(
                libc::AT_FDCWD,
                c_staging.as_ptr(),
                libc::AT_FDCWD,
                c_target.as_ptr(),
                flags,
            )
        };
        if rc != 0 {
            return Err(ModelInstallError::PublicationFailed);
        }
        Ok(())
    }

    #[cfg(not(target_os = "macos"))]
    {
        // Windows has no swap for nonempty directories. The exclusive lock spans both renames.
        let backup = previous_installation(target)?;
        if replacing {
            // Staging is fully verified. An older backup is no longer needed to
            // protect admission, and its name is needed for rollback.
            if existing_directory(&backup)? {
                fs::remove_dir_all(&backup).map_err(|_| ModelInstallError::PublicationFailed)?;
            }
            fs::rename(target, &backup).map_err(|_| ModelInstallError::PublicationFailed)?;
            if fs::rename(staging, target).is_err() {
                let _ = fs::rename(&backup, target);
                return Err(ModelInstallError::PublicationFailed);
            }
        } else {
            fs::rename(staging, target).map_err(|_| ModelInstallError::PublicationFailed)?;
        }
        if matches!(existing_directory(&backup), Ok(true)) {
            let _ = fs::remove_dir_all(&backup);
        }
        Ok(())
    }
}

fn model_http_client() -> Result<reqwest::Client, ModelInstallError> {
    let policy = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 8 {
            return attempt.error("too many redirects");
        }
        if attempt.url().scheme() != "https" {
            return attempt.error("HTTPS downgrade rejected");
        }
        attempt.follow()
    });
    let client = reqwest::Client::builder()
        .redirect(policy)
        .timeout(Duration::from_secs(1800))
        .connect_timeout(Duration::from_secs(30))
        .read_timeout(Duration::from_secs(30));
    #[cfg(test)]
    let client = client.no_proxy();
    client
        .build()
        .map_err(|_| ModelInstallError::DownloadFailed)
}

async fn download_file(
    client: &reqwest::Client,
    url: &str,
    size: u64,
    offset: u64,
    target: &Path,
    active_bytes: &AtomicU64,
    cancel: &AtomicBool,
) -> Result<(), ModelInstallError> {
    use reqwest::header::{ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_RANGE, RANGE};
    let full_request = || client.get(url).header(ACCEPT_ENCODING, "identity");
    let mut request = full_request();
    if offset > 0 {
        request = request.header(RANGE, format!("bytes={offset}-"));
    }
    let mut resp = request
        .send()
        .await
        .map_err(|_| ModelInstallError::DownloadFailed)?;
    if offset > 0 && resp.status() == reqwest::StatusCode::RANGE_NOT_SATISFIABLE {
        // A server can still serve the pinned file after rejecting a resume.
        // Keep the prefix until the full response passes the usual header checks.
        drop(resp);
        if cancel.load(Ordering::Acquire) {
            return Err(ModelInstallError::Cancelled);
        }
        resp = full_request()
            .send()
            .await
            .map_err(|_| ModelInstallError::DownloadFailed)?;
        if resp.status() != reqwest::StatusCode::OK {
            return Err(ModelInstallError::DownloadFailed);
        }
    }

    if resp
        .headers()
        .get(CONTENT_ENCODING)
        .is_some_and(|value| !value.as_bytes().eq_ignore_ascii_case(b"identity"))
    {
        return Err(ModelInstallError::DownloadFailed);
    }
    let start = match resp.status() {
        reqwest::StatusCode::OK => 0,
        reqwest::StatusCode::PARTIAL_CONTENT if offset > 0 => {
            let expected = format!("bytes {offset}-{}/{size}", size - 1);
            if !resp
                .headers()
                .get(CONTENT_RANGE)
                .is_some_and(|range| range.as_bytes() == expected.as_bytes())
            {
                return Err(ModelInstallError::DownloadFailed);
            }
            offset
        }
        _ => return Err(ModelInstallError::DownloadFailed),
    };
    if resp
        .content_length()
        .is_some_and(|length| length != size - start)
    {
        return Err(ModelInstallError::SizeMismatch);
    }
    if cancel.load(Ordering::Acquire) {
        return Err(ModelInstallError::Cancelled);
    }
    let mut out = nofollow_options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(target)
        .map_err(|_| ModelInstallError::StorageUnavailable)?;
    if resume_file_metadata(&out)?.len() != offset {
        return Err(ModelInstallError::StorageUnavailable);
    }
    out.set_len(start)
        .and_then(|()| out.seek(SeekFrom::Start(start)))
        .map_err(|_| ModelInstallError::StorageUnavailable)?;
    active_bytes.store(start, Ordering::Relaxed);
    let mut written = start;
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|_| ModelInstallError::DownloadFailed)?
    {
        if cancel.load(Ordering::Acquire) {
            return Err(ModelInstallError::Cancelled);
        }
        written = written.saturating_add(chunk.len() as u64);
        if written > size {
            return Err(ModelInstallError::SizeMismatch);
        }
        out.write_all(&chunk)
            .map_err(|_| ModelInstallError::StorageUnavailable)?;
        active_bytes.store(written, Ordering::Relaxed);
    }
    if written != size {
        return Err(ModelInstallError::SizeMismatch);
    }
    Ok(())
}

fn default_disk_capacity(path: &Path) -> Result<u64, ModelInstallError> {
    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let cpath = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| ModelInstallError::StorageUnavailable)?;
        let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(cpath.as_ptr(), &mut st) } != 0 {
            return Err(ModelInstallError::StorageUnavailable);
        }
        Ok((st.f_bavail as u64).saturating_mul(st.f_frsize as u64))
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        let mut path: Vec<u16> = path.as_os_str().encode_wide().collect();
        if path.contains(&0) {
            return Err(ModelInstallError::StorageUnavailable);
        }
        path.push(0);
        let mut available = 0;
        let ok = unsafe {
            GetDiskFreeSpaceExW(
                path.as_ptr(),
                &mut available,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(ModelInstallError::StorageUnavailable);
        }
        Ok(available)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        Err(ModelInstallError::StorageUnavailable)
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
