use freely_stt::{ModelInstallError, ModelInstaller, ModelManifest, ModelManifestFile};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::Notify;

#[cfg(unix)]
use std::os::unix::fs::{symlink, PermissionsExt};

const CONTENT: &[u8] = b"pinned test model bytes\n";

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    h.finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>()
}

fn fixture_manifest(path: &str, data: &[u8]) -> ModelManifest {
    let rev = "a".repeat(40);
    ModelManifest {
        schema_version: 1,
        id: "fixture".to_string(),
        name: "Test-only fixture".to_string(),
        repository: "fixture/model".to_string(),
        revision: rev.clone(),
        adapter: "Test target".to_string(),
        adapter_version: "1".to_string(),
        license: "CC0".to_string(),
        license_url: "https://example.com/license".to_string(),
        bytes: data.len() as u64,
        files: vec![ModelManifestFile {
            path: path.to_string(),
            url: format!("https://huggingface.co/fixture/model/resolve/{rev}/{path}"),
            size: data.len() as u64,
            sha256: sha256_hex(data),
        }],
    }
}

fn make_writer_installer(root: PathBuf, data: Vec<u8>) -> ModelInstaller {
    let manifest = fixture_manifest("weights.bin", CONTENT);
    let fetch = Arc::new(
        move |_file: ModelManifestFile, target: PathBuf, _cancel: Arc<AtomicBool>| {
            let bytes = data.clone();
            Box::pin(async move {
                fs::write(&target, &bytes).map_err(|_| ModelInstallError::StorageUnavailable)
            })
                as std::pin::Pin<
                    Box<dyn std::future::Future<Output = Result<(), ModelInstallError>> + Send>,
                >
        },
    );
    ModelInstaller::with_hooks(
        root,
        manifest,
        Arc::new(|_| Ok(10 * 1_024 * 1_024 * 1_024)),
        Some(fetch),
    )
    .unwrap()
}

#[tokio::test]
async fn install_verify_repair_and_remove_use_actual_filesystem_transaction() {
    let dir = TempDir::new().unwrap();
    let installer = make_writer_installer(dir.path().to_path_buf(), CONTENT.to_vec());
    let cancel = Arc::new(AtomicBool::new(false));
    let target = installer.install(Arc::clone(&cancel)).await.unwrap();
    let marker = target.join("old-directory-marker");
    fs::write(&marker, b"old").unwrap();

    assert_eq!(installer.verified_installation(&cancel).unwrap(), target);
    assert_eq!(
        installer.install(Arc::clone(&cancel)).await.unwrap(),
        target
    );
    assert!(!marker.exists());
    assert_eq!(fs::read(target.join("weights.bin")).unwrap(), CONTENT);
    assert!(!dir.path().join("active-model").exists());
    assert!(fs::read_dir(dir.path()).unwrap().all(|e| !e
        .unwrap()
        .file_name()
        .to_string_lossy()
        .starts_with(".install-")));

    installer.remove_installed_model().unwrap();
    assert!(!target.exists());
    installer.remove_installed_model().unwrap();
}

#[tokio::test]
async fn rechecking_changed_files_clears_the_verified_progress() {
    let dir = TempDir::new().unwrap();
    let mut installer = make_writer_installer(dir.path().to_owned(), CONTENT.to_vec());
    let cancel = Arc::new(AtomicBool::new(false));
    let target = installer.install(cancel.clone()).await.unwrap();
    assert_eq!(installer.progress().phase, "Verified");

    installer.manifest.schema_version = 2;
    assert_eq!(
        installer.verified_installation(&cancel),
        Err(ModelInstallError::InvalidManifest)
    );
    assert_eq!(installer.progress().fraction(), 0.0);
    installer.manifest.schema_version = 1;
    installer.verified_installation(&cancel).unwrap();

    fs::write(target.join("weights.bin"), vec![0; CONTENT.len()]).unwrap();
    assert_eq!(
        installer.verified_installation(&cancel),
        Err(ModelInstallError::ChecksumMismatch)
    );
    assert_ne!(installer.progress().phase, "Verified");
    assert_eq!(installer.progress().fraction(), 0.0);

    fs::write(target.join("weights.bin"), CONTENT).unwrap();
    installer.verified_installation(&cancel).unwrap();
    fs::remove_dir_all(target).unwrap();
    assert_eq!(
        installer.verified_installation(&cancel),
        Err(ModelInstallError::NotInstalled)
    );
    assert_eq!(installer.progress().phase, "Not installed");
    assert_eq!(installer.progress().completed_bytes, 0);
}

#[tokio::test]
async fn removing_an_already_deleted_cache_clears_local_progress() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("models");
    let installer = make_writer_installer(root.clone(), CONTENT.to_vec());
    installer
        .install(Arc::new(AtomicBool::new(false)))
        .await
        .unwrap();
    fs::remove_dir_all(root).unwrap();
    installer.remove_installed_model().unwrap();
    assert_eq!(installer.progress().phase, "Not installed");
    assert_eq!(installer.progress().completed_bytes, 0);
}

#[tokio::test]
async fn checksum_failure_preserves_old_model_and_removes_staging() {
    let dir = TempDir::new().unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let good = make_writer_installer(dir.path().to_path_buf(), CONTENT.to_vec());
    let target = good.install(Arc::clone(&cancel)).await.unwrap();

    let corrupt = make_writer_installer(dir.path().to_path_buf(), vec![120u8; CONTENT.len()]);
    assert_eq!(
        corrupt.install(Arc::clone(&cancel)).await.unwrap_err(),
        ModelInstallError::ChecksumMismatch
    );
    assert_eq!(fs::read(target.join("weights.bin")).unwrap(), CONTENT);
    assert!(fs::read_dir(dir.path()).unwrap().all(|e| !e
        .unwrap()
        .file_name()
        .to_string_lossy()
        .starts_with(".install-")));
}

#[cfg(unix)]
#[tokio::test]
async fn actual_rename_permission_failure_preserves_previous_installation() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().to_path_buf();
    let cancel = Arc::new(AtomicBool::new(false));
    let good = make_writer_installer(root.clone(), CONTENT.to_vec());
    let target = good.install(Arc::clone(&cancel)).await.unwrap();
    let marker = target.join("old-directory-marker");
    fs::write(&marker, b"old").unwrap();

    let root_for_hook = root.clone();
    let fail_publish = ModelInstaller::with_hooks(
        root.clone(),
        fixture_manifest("weights.bin", CONTENT),
        Arc::new(|_| Ok(10 * 1_024 * 1_024 * 1_024)),
        Some(Arc::new(move |_f, dest, _c| {
            let r = root_for_hook.clone();
            Box::pin(async move {
                fs::write(&dest, CONTENT).map_err(|_| ModelInstallError::StorageUnavailable)?;
                fs::set_permissions(&r, fs::Permissions::from_mode(0o500))
                    .map_err(|_| ModelInstallError::StorageUnavailable)?;
                Ok(())
            })
        })),
    )
    .unwrap();

    assert_eq!(
        fail_publish.install(Arc::clone(&cancel)).await.unwrap_err(),
        ModelInstallError::PublicationFailed
    );
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(marker.exists());
    assert_eq!(fs::read(target.join("weights.bin")).unwrap(), CONTENT);

    good.install(Arc::clone(&cancel)).await.unwrap();
    assert!(fs::read_dir(&root).unwrap().all(|e| !e
        .unwrap()
        .file_name()
        .to_string_lossy()
        .starts_with(".install-")));
}

#[tokio::test]
async fn cancelled_download_cleans_staging_and_releases_process_lock() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().to_path_buf();
    let ok_cancel = Arc::new(AtomicBool::new(false));
    let good = make_writer_installer(root.clone(), CONTENT.to_vec());
    let target = good.install(Arc::clone(&ok_cancel)).await.unwrap();

    let started = Arc::new(Notify::new());
    let st_c = Arc::clone(&started);
    let slow = Arc::new(
        ModelInstaller::with_hooks(
            root.clone(),
            fixture_manifest("weights.bin", CONTENT),
            Arc::new(|_| Ok(10 * 1_024 * 1_024 * 1_024)),
            Some(Arc::new(move |_f, dest, _| {
                let st = Arc::clone(&st_c);
                Box::pin(async move {
                    fs::write(&dest, b"partial").unwrap();
                    st.notify_one();
                    std::future::pending().await
                })
            })),
        )
        .unwrap(),
    );

    let cancel = Arc::new(AtomicBool::new(false));
    let slow_task = {
        let s = Arc::clone(&slow);
        let c = Arc::clone(&cancel);
        tokio::spawn(async move { s.install(c).await })
    };
    tokio::time::timeout(Duration::from_secs(2), started.notified())
        .await
        .expect("staged download did not start");

    let competing = make_writer_installer(root.clone(), CONTENT.to_vec());
    assert_eq!(
        competing.install(Arc::clone(&ok_cancel)).await.unwrap_err(),
        ModelInstallError::Busy
    );

    cancel.store(true, Ordering::Release);
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), slow_task)
            .await
            .expect("cancellation did not interrupt the stalled download")
            .unwrap()
            .unwrap_err(),
        ModelInstallError::Cancelled
    );
    assert_eq!(fs::read(target.join("weights.bin")).unwrap(), CONTENT);
    assert!(fs::read_dir(&root).unwrap().all(|e| !e
        .unwrap()
        .file_name()
        .to_string_lossy()
        .starts_with(".install-")));

    competing.install(Arc::clone(&ok_cancel)).await.unwrap();
}

#[tokio::test]
async fn aborted_install_removes_partial_stage_and_allows_same_instance_retry() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    let cancel = Arc::new(AtomicBool::new(false));
    let good = make_writer_installer(root.to_path_buf(), CONTENT.to_vec());
    let target = good.install(Arc::clone(&cancel)).await.unwrap();
    let started = Arc::new(Notify::new());
    let attempts = AtomicUsize::new(0);
    let started_for_hook = Arc::clone(&started);
    let installer = Arc::new(
        ModelInstaller::with_hooks(
            root,
            fixture_manifest("weights.bin", CONTENT),
            Arc::new(|_| Ok(u64::MAX)),
            Some(Arc::new(move |_, destination, _| {
                let first = attempts.fetch_add(1, Ordering::Relaxed) == 0;
                let started = Arc::clone(&started_for_hook);
                Box::pin(async move {
                    if first {
                        fs::write(&destination, b"unfinished").unwrap();
                        started.notify_one();
                        std::future::pending().await
                    } else {
                        fs::write(&destination, CONTENT).unwrap();
                        Ok(())
                    }
                })
            })),
        )
        .unwrap(),
    );
    let abandoned = {
        let installer = Arc::clone(&installer);
        let cancel = Arc::clone(&cancel);
        tokio::spawn(async move { installer.install(cancel).await })
    };
    tokio::time::timeout(Duration::from_secs(2), started.notified())
        .await
        .expect("staged download did not start");
    assert_eq!(
        installer.verified_installation(&cancel),
        Err(ModelInstallError::Busy)
    );
    abandoned.abort();
    assert!(abandoned.await.unwrap_err().is_cancelled());
    assert_eq!(fs::read(target.join("weights.bin")).unwrap(), CONTENT);
    assert!(fs::read_dir(root).unwrap().all(|entry| !entry
        .unwrap()
        .file_name()
        .to_string_lossy()
        .starts_with(".install-")));
    assert_eq!(installer.install(cancel).await.unwrap(), target);
}

#[test]
fn installation_respects_a_lock_held_by_another_process() {
    const PROBE_ROOT: &str = "FREELY_INSTALLER_TEST_LOCK_PROBE";
    let cancel = AtomicBool::new(false);
    if let Some(root) = std::env::var_os(PROBE_ROOT) {
        let installer = make_writer_installer(root.into(), CONTENT.to_vec());
        assert_eq!(
            installer.verified_installation(&cancel),
            Err(ModelInstallError::Busy)
        );
        return;
    }

    let dir = TempDir::new().unwrap();
    let installer = make_writer_installer(dir.path().to_path_buf(), CONTENT.to_vec());
    let target = installer.installation_path();
    fs::create_dir(&target).unwrap();
    fs::write(target.join("weights.bin"), CONTENT).unwrap();
    let handle = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(dir.path().join(".install.lock"))
        .unwrap();
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        // Swift opens this same path and acquires flock directly.
        assert_eq!(
            unsafe { libc::flock(handle.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
    }
    #[cfg(not(unix))]
    handle.try_lock().unwrap();
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "installation_respects_a_lock_held_by_another_process",
        ])
        .env(PROBE_ROOT, dir.path())
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr),
    );
    drop(handle);
    assert_eq!(installer.verified_installation(&cancel).unwrap(), target);
}

#[cfg(not(target_os = "macos"))]
#[tokio::test]
async fn verification_recovers_a_directory_from_an_interrupted_replacement() {
    let dir = TempDir::new().unwrap();
    let installer = make_writer_installer(dir.path().to_path_buf(), CONTENT.to_vec());
    let cancel = Arc::new(AtomicBool::new(false));
    let target = installer.install(Arc::clone(&cancel)).await.unwrap();
    let backup = dir
        .path()
        .join(format!(".previous-fixture-{}", "a".repeat(40)));
    fs::rename(&target, &backup).unwrap();

    assert_eq!(installer.verified_installation(&cancel).unwrap(), target);
    assert_eq!(fs::read(target.join("weights.bin")).unwrap(), CONTENT);
    assert!(!backup.exists());
}

#[tokio::test]
async fn low_space_stops_before_download_or_publication() {
    let dir = TempDir::new().unwrap();
    let installer = ModelInstaller::with_hooks(
        dir.path(),
        fixture_manifest("weights.bin", CONTENT),
        Arc::new(|_| Ok(0)),
        Some(Arc::new(|_, _, _| {
            Box::pin(async move { panic!("download must not start with insufficient space") })
        })),
    )
    .unwrap();
    let err = installer
        .install(Arc::new(AtomicBool::new(false)))
        .await
        .unwrap_err();
    assert_eq!(
        err,
        ModelInstallError::InsufficientSpace {
            required: (CONTENT.len() as u64) * 2 + 256 * 1_024 * 1_024
        }
    );
}

#[test]
fn rejects_malformed_manifest_without_overflow_and_validates_bundled_manifest() {
    let valid = fixture_manifest("weights.bin", CONTENT);
    let impossible = ModelManifest {
        files: vec![
            ModelManifestFile {
                path: "bad".into(),
                url: valid.files[0].url.clone(),
                size: u64::MAX,
                sha256: valid.files[0].sha256.clone(),
            },
            ModelManifestFile {
                path: "other".into(),
                url: valid.files[0].url.clone(),
                size: u64::MAX,
                sha256: valid.files[0].sha256.clone(),
            },
        ],
        ..valid
    };
    assert_eq!(
        impossible.validate(),
        Err(ModelInstallError::InvalidManifest)
    );
    assert_eq!(
        fixture_manifest("../escape", CONTENT).validate(),
        Err(ModelInstallError::InvalidManifest)
    );

    // Validate the real bundled Core ML manifest (21 files, 483,105,645 bytes).
    let manifest_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../Resources/Models/macos-parakeet-v3.json");
    let raw = fs::read(&manifest_path).expect("read bundled Parakeet manifest");
    let bundled = ModelManifest::from_json_bytes(&raw).expect("bundled manifest must validate");
    assert_eq!(bundled.files.len(), 21);
    assert_eq!(bundled.bytes, 483_105_645);
}

#[test]
fn rejects_manifest_entries_that_alias_on_supported_filesystems() {
    for path in [
        "C:/weights.bin",
        "weights.bin:alternate",
        "NUL.dat",
        "model./weights.bin",
    ] {
        assert_eq!(
            fixture_manifest(path, CONTENT).validate(),
            Err(ModelInstallError::InvalidManifest),
            "{path}",
        );
    }
    for alias in ["WEIGHTS.bin", "weights.bin/submodel"] {
        let mut manifest = fixture_manifest("weights.bin", CONTENT);
        manifest
            .files
            .push(fixture_manifest(alias, CONTENT).files.remove(0));
        manifest.bytes += CONTENT.len() as u64;
        assert_eq!(
            manifest.validate(),
            Err(ModelInstallError::InvalidManifest),
            "{alias}"
        );
    }
}

#[tokio::test]
async fn rejects_metadata_changed_after_installer_construction() {
    let dir = TempDir::new().unwrap();
    let mut installer = make_writer_installer(dir.path().to_path_buf(), CONTENT.to_vec());
    installer.manifest.files[0].path = "../weights.bin".to_string();
    let cancel = Arc::new(AtomicBool::new(false));

    assert_eq!(
        installer.install(Arc::clone(&cancel)).await,
        Err(ModelInstallError::InvalidManifest)
    );
    assert_eq!(
        installer.verified_installation(&cancel),
        Err(ModelInstallError::InvalidManifest)
    );
    assert_eq!(
        installer.remove_installed_model(),
        Err(ModelInstallError::InvalidManifest)
    );
    assert!(fs::read_dir(dir.path()).unwrap().next().is_none());
}

#[cfg(unix)]
#[test]
fn hashes_actual_bytes_and_rejects_links_and_special_files() {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let dir = TempDir::new().unwrap();
    let real = dir.path().join("real");
    fs::create_dir_all(&real).unwrap();
    let file = real.join("weights.bin");
    fs::write(&file, CONTENT).unwrap();
    let cancel = AtomicBool::new(false);
    let m = fixture_manifest("weights.bin", CONTENT);
    ModelInstaller::verify_file(&m.files[0], &file, &cancel).unwrap();

    let leaf = dir.path().join("weights.bin");
    symlink(&file, &leaf).unwrap();
    assert_eq!(
        ModelInstaller::verify_file(&m.files[0], &leaf, &cancel),
        Err(ModelInstallError::UnsafeFile)
    );

    symlink(&real, dir.path().join("linked")).unwrap();
    assert_eq!(
        ModelInstaller::verify_directory(
            dir.path(),
            &fixture_manifest("linked/weights.bin", CONTENT),
            &cancel
        ),
        Err(ModelInstallError::UnsafeFile)
    );
    assert_eq!(fs::read(&file).unwrap(), CONTENT);

    let fifo = dir.path().join("named-pipe");
    let path = CString::new(fifo.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    assert_eq!(
        ModelInstaller::verify_file(&m.files[0], &fifo, &cancel),
        Err(ModelInstallError::UnsafeFile)
    );
}
