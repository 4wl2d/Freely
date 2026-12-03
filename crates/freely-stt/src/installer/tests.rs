use super::*;
use std::io::{BufRead, BufReader};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc;
use std::thread::JoinHandle;

const CONTENT: &[u8] = b"0123456789abcdef";
const OFFSET: usize = 6;
const FULL_HEADER: &str = "HTTP/1.1 200 OK\r\nContent-Length: 16\r\nConnection: close\r\n\r\n";
const RANGE_HEADER: &str =
    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 6-15/16\r\nContent-Length: 10\r\nConnection: close\r\n\r\n";
const REJECTED_RANGE_HEADER: &str =
    "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */16\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

#[cfg(unix)]
#[test]
fn dropping_a_lock_releases_it_even_when_a_child_inherited_the_descriptor() {
    let root = tempfile::tempdir().unwrap();
    let lock = installation_lock(root.path(), true).unwrap();
    // A concurrent fork inherits the same open-file description until exec
    // closes its CLOEXEC descriptor. A duplicate models the inheritance until then.
    let inherited = lock.0.try_clone().unwrap();
    drop(lock);
    assert!(installation_lock(root.path(), true).is_ok());
    drop(inherited);
}

fn fixture(root: &Path, capacity: u64) -> ModelInstaller {
    let revision = "a".repeat(40);
    let manifest = ModelManifest {
        schema_version: 1,
        id: "test".into(),
        name: "Test model".into(),
        repository: "test/model".into(),
        revision: revision.clone(),
        adapter: "test".into(),
        adapter_version: "1".into(),
        license: "CC0".into(),
        license_url: "https://example.com/license".into(),
        bytes: CONTENT.len() as u64,
        files: vec![ModelManifestFile {
            path: "weights/model.bin".into(),
            url: format!("https://huggingface.co/test/model/resolve/{revision}/weights/model.bin"),
            size: CONTENT.len() as u64,
            sha256: hex_lower(&Sha256::digest(CONTENT)),
        }],
    };
    ModelInstaller::with_hooks(root, manifest, Arc::new(move |_| Ok(capacity)), None).unwrap()
}

#[test]
fn recovery_restores_a_verified_backup_over_a_corrupt_live_directory() {
    let root = tempfile::tempdir().unwrap();
    let installer = fixture(root.path(), 0);
    let target = installer.installation_path();
    let backup = previous_installation(&target).unwrap();
    let file = &installer.manifest.files[0].path;
    let corrupt = b"fedcba9876543210";
    for (directory, contents) in [(&target, corrupt.as_slice()), (&backup, CONTENT)] {
        let path = directory.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    let cancel = AtomicBool::new(true);
    assert_eq!(
        recover_previous_installation(&target, &installer.manifest, &cancel),
        Err(ModelInstallError::Cancelled)
    );
    assert_eq!(fs::read(target.join(file)).unwrap(), corrupt);
    assert_eq!(fs::read(backup.join(file)).unwrap(), CONTENT);

    cancel.store(false, Ordering::Release);
    assert!(recover_previous_installation(&target, &installer.manifest, &cancel).unwrap());
    assert_eq!(installer.verified_installation(&cancel).unwrap(), target);
    assert_eq!(fs::read(target.join(file)).unwrap(), CONTENT);
    assert!(!backup.exists());
}

#[test]
fn recovery_preserves_both_directories_when_neither_matches_the_manifest() {
    let root = tempfile::tempdir().unwrap();
    let installer = fixture(root.path(), 0);
    let target = installer.installation_path();
    let backup = previous_installation(&target).unwrap();
    let file = &installer.manifest.files[0].path;
    for (directory, contents) in [(&target, b"incomplete".as_slice()), (&backup, b"invalid")] {
        let path = directory.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    assert!(
        !recover_previous_installation(&target, &installer.manifest, &AtomicBool::new(false))
            .unwrap()
    );
    assert_eq!(fs::read(target.join(file)).unwrap(), b"incomplete");
    assert_eq!(fs::read(backup.join(file)).unwrap(), b"invalid");
}

#[test]
fn model_removal_leaves_the_backup_when_the_live_path_is_not_a_directory() {
    let root = tempfile::tempdir().unwrap();
    let installer = fixture(root.path(), 0);
    let target = installer.installation_path();
    let backup = previous_installation(&target)
        .unwrap()
        .join(&installer.manifest.files[0].path);
    fs::write(&target, b"unexpected file").unwrap();
    fs::create_dir_all(backup.parent().unwrap()).unwrap();
    fs::write(&backup, CONTENT).unwrap();

    assert_eq!(
        installer.remove_installed_model(),
        Err(ModelInstallError::UnsafeFile)
    );
    assert_eq!(fs::read(target).unwrap(), b"unexpected file");
    assert_eq!(fs::read(backup).unwrap(), CONTENT);
}

#[cfg(not(target_os = "macos"))]
#[tokio::test]
async fn repair_uses_verified_backup_before_checking_download_capacity() {
    let root = tempfile::tempdir().unwrap();
    let installer = fixture(root.path(), 0);
    let target = installer.installation_path();
    let backup = previous_installation(&target).unwrap();
    let file = &installer.manifest.files[0].path;
    for (directory, contents) in [(&target, b"incomplete".as_slice()), (&backup, CONTENT)] {
        let path = directory.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    assert_eq!(
        installer
            .install(Arc::new(AtomicBool::new(false)))
            .await
            .unwrap(),
        target
    );
    assert_eq!(fs::read(target.join(file)).unwrap(), CONTENT);
    assert_eq!(installer.progress().completed_bytes, CONTENT.len() as u64);
}

fn resume_file(installer: &ModelInstaller) -> PathBuf {
    let path = installer
        .resume_directory()
        .unwrap()
        .join("weights/model.bin");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    path
}

fn read_range(stream: &mut TcpStream) -> Option<String> {
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut reader = BufReader::new(stream);
    let mut range = None;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
            return range;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("range") {
                range = Some(value.trim().into());
            }
        }
    }
}

fn serve<T: Send + 'static>(
    run: impl FnOnce(TcpListener) -> T + Send + 'static,
) -> (String, JoinHandle<T>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    (
        format!("http://{address}/weights/model.bin"),
        std::thread::spawn(move || run(listener)),
    )
}

fn respond(listener: &TcpListener, headers: &str, body: &[u8]) -> Option<String> {
    let (mut stream, _) = listener.accept().unwrap();
    let range = read_range(&mut stream);
    stream.write_all(headers.as_bytes()).unwrap();
    stream.write_all(body).unwrap();
    range
}

#[tokio::test]
async fn cancelled_download_can_resume_with_another_installer() {
    let root = tempfile::tempdir().unwrap();
    let installer = Arc::new(fixture(root.path(), u64::MAX));
    let cancel = Arc::new(AtomicBool::new(false));
    let (release, stalled) = mpsc::channel();
    let (url, server) = serve(move |listener| {
        let (mut stream, _) = listener.accept().unwrap();
        assert_eq!(read_range(&mut stream), None);
        stream.write_all(FULL_HEADER.as_bytes()).unwrap();
        stream.write_all(&CONTENT[..OFFSET]).unwrap();
        stalled.recv_timeout(Duration::from_secs(5)).unwrap();
    });
    let install = {
        let installer = installer.clone();
        let cancel = cancel.clone();
        tokio::spawn(async move { installer.install_with_url(cancel, |_| url.clone()).await })
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        while installer.progress().completed_bytes < OFFSET as u64 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    cancel.store(true, Ordering::Release);
    assert_eq!(install.await.unwrap(), Err(ModelInstallError::Cancelled));
    release.send(()).unwrap();
    server.join().unwrap();
    assert_eq!(installer.progress().completed_bytes, OFFSET as u64);
    assert_eq!(
        fs::read(resume_file(&installer)).unwrap(),
        &CONTENT[..OFFSET]
    );
    assert!(!installer.installation_path().exists());
    drop(installer);

    // The retained prefix is already occupying disk space.
    let capacity = (CONTENT.len() * 2 - OFFSET) as u64 + 256 * 1_024 * 1_024;
    let installer = fixture(root.path(), capacity);
    let (url, server) = serve(|listener| respond(&listener, RANGE_HEADER, &CONTENT[OFFSET..]));
    let cancel = Arc::new(AtomicBool::new(false));
    let installed = installer
        .install_with_url(cancel.clone(), |_| url.clone())
        .await
        .unwrap();
    assert_eq!(server.join().unwrap().as_deref(), Some("bytes=6-"));
    assert_eq!(
        fs::read(installed.join("weights/model.bin")).unwrap(),
        CONTENT
    );
    assert_eq!(installer.verified_installation(&cancel).unwrap(), installed);
    assert!(!installer.resume_directory().unwrap().exists());
}

#[tokio::test]
async fn wrong_range_leaves_an_interrupted_prefix_intact() {
    let root = tempfile::tempdir().unwrap();
    let installer = fixture(root.path(), u64::MAX);
    let (url, server) = serve(|listener| respond(&listener, FULL_HEADER, &CONTENT[..OFFSET]));
    let cancel = Arc::new(AtomicBool::new(false));
    assert_eq!(
        installer
            .install_with_url(cancel.clone(), |_| url.clone())
            .await,
        Err(ModelInstallError::DownloadFailed)
    );
    assert_eq!(server.join().unwrap(), None);
    let partial = resume_file(&installer);
    assert_eq!(fs::read(&partial).unwrap(), &CONTENT[..OFFSET]);
    let (url, server) = serve(|listener| {
        let wrong = RANGE_HEADER.replace("bytes 6-15/16", "bytes 5-14/16");
        respond(&listener, &wrong, &CONTENT[OFFSET..])
    });
    assert_eq!(
        installer
            .install_with_url(cancel.clone(), |_| url.clone())
            .await,
        Err(ModelInstallError::DownloadFailed)
    );
    assert_eq!(server.join().unwrap().as_deref(), Some("bytes=6-"));
    assert_eq!(fs::read(&partial).unwrap(), &CONTENT[..OFFSET]);

    let (url, server) = serve(|listener| respond(&listener, FULL_HEADER, CONTENT));
    let installed = installer
        .install_with_url(cancel, |_| url.clone())
        .await
        .unwrap();
    assert_eq!(server.join().unwrap().as_deref(), Some("bytes=6-"));
    assert_eq!(
        fs::read(installed.join("weights/model.bin")).unwrap(),
        CONTENT
    );
}

#[tokio::test]
async fn rejected_range_retries_once_without_resuming_and_publishes_verified_weights() {
    let root = tempfile::tempdir().unwrap();
    let installer = fixture(root.path(), u64::MAX);
    fs::write(resume_file(&installer), &CONTENT[..OFFSET]).unwrap();
    let (url, server) = serve(|listener| {
        [
            respond(&listener, REJECTED_RANGE_HEADER, &[]),
            respond(&listener, FULL_HEADER, CONTENT),
        ]
    });
    let cancel = Arc::new(AtomicBool::new(false));
    let installed = installer
        .install_with_url(cancel.clone(), |_| url.clone())
        .await
        .unwrap();
    assert_eq!(server.join().unwrap(), [Some("bytes=6-".into()), None]);
    assert_eq!(installer.verified_installation(&cancel).unwrap(), installed);
    assert_eq!(
        fs::read(installed.join("weights/model.bin")).unwrap(),
        CONTENT
    );
}

#[tokio::test]
async fn rejected_range_and_wrong_full_length_keep_the_prefix_and_installed_weights() {
    let root = tempfile::tempdir().unwrap();
    let installer = fixture(root.path(), u64::MAX);
    let partial = resume_file(&installer);
    fs::write(&partial, &CONTENT[..OFFSET]).unwrap();
    let installed = installer.installation_path().join("weights/model.bin");
    fs::create_dir_all(installed.parent().unwrap()).unwrap();
    fs::write(&installed, CONTENT).unwrap();
    let (url, server) = serve(|listener| {
        let wrong_length = FULL_HEADER.replace("Content-Length: 16", "Content-Length: 15");
        [
            respond(&listener, REJECTED_RANGE_HEADER, &[]),
            respond(&listener, &wrong_length, &CONTENT[..15]),
        ]
    });
    let cancel = Arc::new(AtomicBool::new(false));
    assert_eq!(
        installer.install_with_url(cancel, |_| url.clone()).await,
        Err(ModelInstallError::SizeMismatch)
    );
    assert_eq!(server.join().unwrap(), [Some("bytes=6-".into()), None]);
    assert_eq!(fs::read(partial).unwrap(), &CONTENT[..OFFSET]);
    assert_eq!(fs::read(installed).unwrap(), CONTENT);
}

#[tokio::test]
async fn corrupt_resume_prefix_restarts_and_verifies_the_complete_response() {
    let root = tempfile::tempdir().unwrap();
    let installer = fixture(root.path(), u64::MAX);
    fs::write(resume_file(&installer), b"xxxxxx").unwrap();
    let (url, server) = serve(|listener| {
        [
            respond(&listener, RANGE_HEADER, &CONTENT[OFFSET..]),
            respond(&listener, FULL_HEADER, CONTENT),
        ]
    });
    let cancel = Arc::new(AtomicBool::new(false));
    let installed = installer
        .install_with_url(cancel, |_| url.clone())
        .await
        .unwrap();
    assert_eq!(server.join().unwrap(), [Some("bytes=6-".into()), None]);
    assert_eq!(
        fs::read(installed.join("weights/model.bin")).unwrap(),
        CONTENT
    );
}

#[tokio::test]
async fn resume_never_writes_through_a_link_into_an_installed_model() {
    let root = tempfile::tempdir().unwrap();
    let installer = fixture(root.path(), u64::MAX);
    let installed = installer.installation_path().join("weights/model.bin");
    fs::create_dir_all(installed.parent().unwrap()).unwrap();
    fs::write(&installed, CONTENT).unwrap();
    fs::hard_link(&installed, resume_file(&installer)).unwrap();
    assert_eq!(
        installer
            .install_with_url(Arc::new(AtomicBool::new(false)), |_| {
                panic!("must not download into a hardlink")
            })
            .await,
        Err(ModelInstallError::UnsafeFile)
    );
    assert_eq!(fs::read(&installed).unwrap(), CONTENT);
    installer.remove_installed_model().unwrap();
    assert!(!installer.resume_directory().unwrap().exists());
}
