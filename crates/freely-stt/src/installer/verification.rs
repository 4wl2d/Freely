//! Verify exactly the bytes read through a non-following handle. Hashing a
//! large download runs on the blocking pool so progress and cancellation can run.

use super::storage::{
    check_model_file_parents, existing_directory, nofollow_options, regular_file_metadata,
    resume_file_metadata,
};
use super::{hex_lower, ModelInstallError, ModelInstaller, ModelManifest, ModelManifestFile};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

const HASH_CHUNK_BYTES: usize = 256 * 1_024; // 256 KiB

impl ModelInstaller {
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
}

pub(super) async fn verify_staged_file(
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
