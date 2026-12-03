use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

pub fn publish_new_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    publish_with(path, |file| file.write_all(bytes))
}

fn publish_with(path: &Path, write: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<()> {
    let directory = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing export directory"))?;
    let mut staging = tempfile::Builder::new().make_in(directory, |path| {
        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows::Win32::Storage::FileSystem::FILE_SHARE_DELETE;

            // Allow the final rename while keeping staged data closed to other readers and writers.
            options.share_mode(FILE_SHARE_DELETE.0);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;

            options.mode(0o600);
        }
        options.open(path)
    })?;
    write(staging.as_file_mut())?;
    staging.as_file().sync_all()?;
    staging
        .persist_noclobber(path)
        .map_err(|error| error.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_partial_write_leaves_the_selected_path_available_for_retry() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("meeting.md");
        let result = publish_with(&path, |file| {
            file.write_all(b"partial transcript")?;
            Err(io::Error::other("injected write failure"))
        });
        assert_eq!(result.unwrap_err().to_string(), "injected write failure");
        assert!(!path.exists());
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);

        publish_new_file(&path, b"complete transcript").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"complete transcript");
    }

    #[test]
    fn a_failed_publish_preserves_existing_bytes_and_removes_staging() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("meeting.txt");
        std::fs::write(&path, b"existing transcript").unwrap();
        assert_eq!(
            publish_new_file(&path, b"new transcript")
                .unwrap_err()
                .kind(),
            io::ErrorKind::AlreadyExists,
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"existing transcript");
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn staged_bytes_are_not_readable_before_publication() {
        use windows::Win32::Foundation::ERROR_SHARING_VIOLATION;

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("meeting.txt");
        publish_with(&path, |file| {
            file.write_all(b"transcript")?;
            let staging = std::fs::read_dir(directory.path())?.next().unwrap()?.path();
            assert_ne!(staging, path);
            assert_eq!(
                std::fs::read(staging).unwrap_err().raw_os_error(),
                Some(ERROR_SHARING_VIOLATION.0 as i32),
            );
            Ok(())
        })
        .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"transcript");
    }
}
