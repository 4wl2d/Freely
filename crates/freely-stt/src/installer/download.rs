//! Fetch and verify one pinned file at a time. The staging directory survives
//! an interrupted HTTP transfer. Custom fetchers always get a fresh directory.

use super::storage::{
    check_model_file_parents, nofollow_options, resume_file_metadata, resume_file_size,
};
use super::verification::verify_staged_file;
use super::{FetchFileFn, ModelInstallError, ModelInstaller, ModelManifestFile};
use std::fs;
use std::io::{Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc,
};
use std::time::Duration;

enum FileSource<'a> {
    Http(reqwest::Client),
    Custom(&'a FetchFileFn),
}

pub(super) struct FileTransfer<'a> {
    installer: &'a ModelInstaller,
    cancel: &'a Arc<AtomicBool>,
    source: FileSource<'a>,
}

impl<'a> FileTransfer<'a> {
    pub(super) fn new(
        installer: &'a ModelInstaller,
        cancel: &'a Arc<AtomicBool>,
    ) -> Result<Self, ModelInstallError> {
        let source = match &installer.fetch_file {
            Some(fetch) => FileSource::Custom(fetch),
            None => FileSource::Http(model_http_client()?),
        };
        Ok(Self {
            installer,
            cancel,
            source,
        })
    }

    pub(super) fn can_resume(&self) -> bool {
        matches!(self.source, FileSource::Http(_))
    }

    pub(super) async fn stage_file(
        &self,
        stage: &Path,
        file: &ModelManifestFile,
        completed: u64,
        download_url: &impl Fn(&ModelManifestFile) -> String,
    ) -> Result<(), ModelInstallError> {
        if self.cancel.load(Ordering::Acquire) {
            return Err(ModelInstallError::Cancelled);
        }
        check_model_file_parents(stage, &file.path, true)?;
        let destination = stage.join(&file.path);
        let mut offset = if self.can_resume() {
            resume_file_size(&destination, file.size)?
        } else {
            0
        };

        loop {
            self.installer.set_progress("Downloading model", completed);
            self.installer.active_bytes.store(offset, Ordering::Relaxed);
            tokio::select! {
                biased;
                _ = wait_for_cancellation(self.cancel) => return Err(ModelInstallError::Cancelled),
                result = self.fetch(file, &destination, offset, download_url) => result?,
            }

            self.installer
                .set_progress("Verifying model", completed + file.size);
            check_model_file_parents(stage, &file.path, false)?;
            let verified = verify_staged_file(
                file.clone(),
                destination.clone(),
                self.cancel.clone(),
                self.can_resume(),
            )
            .await;
            if !self.can_resume() || !matches!(verified, Err(ModelInstallError::ChecksumMismatch)) {
                return verified;
            }

            // A stale prefix can poison an otherwise good response. Remove it
            // and make exactly one full attempt. Fresh mismatches are terminal.
            fs::remove_file(&destination).map_err(|_| ModelInstallError::StorageUnavailable)?;
            self.installer.set_progress("Downloading model", completed);
            if offset == 0 {
                return verified;
            }
            offset = 0;
        }
    }

    async fn fetch(
        &self,
        file: &ModelManifestFile,
        destination: &Path,
        offset: u64,
        download_url: &impl Fn(&ModelManifestFile) -> String,
    ) -> Result<(), ModelInstallError> {
        match &self.source {
            FileSource::Custom(fetch) => {
                fetch(file.clone(), destination.to_owned(), self.cancel.clone()).await
            }
            FileSource::Http(_) if offset == file.size => Ok(()),
            FileSource::Http(client) => {
                let response =
                    request_file(client, &download_url(file), file.size, offset, self.cancel)
                        .await?;
                write_response(
                    response,
                    destination,
                    &self.installer.active_bytes,
                    self.cancel,
                )
                .await
            }
        }
    }
}

async fn wait_for_cancellation(cancel: &AtomicBool) {
    while !cancel.load(Ordering::Acquire) {
        tokio::time::sleep(Duration::from_millis(25)).await;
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

struct CheckedResponse {
    body: reqwest::Response,
    size: u64,
    /// Expected prefix on disk when the request started.
    retained_bytes: u64,
    /// May be zero even with a retained prefix if the server sent a full response.
    write_from: u64,
}

/// Check the status and byte range before opening the retained prefix for writing.
async fn request_file(
    client: &reqwest::Client,
    url: &str,
    size: u64,
    offset: u64,
    cancel: &AtomicBool,
) -> Result<CheckedResponse, ModelInstallError> {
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
    Ok(CheckedResponse {
        body: resp,
        size,
        retained_bytes: offset,
        write_from: start,
    })
}

async fn write_response(
    mut response: CheckedResponse,
    target: &Path,
    active_bytes: &AtomicU64,
    cancel: &AtomicBool,
) -> Result<(), ModelInstallError> {
    if cancel.load(Ordering::Acquire) {
        return Err(ModelInstallError::Cancelled);
    }
    let mut out = nofollow_options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(target)
        .map_err(|_| ModelInstallError::StorageUnavailable)?;
    if resume_file_metadata(&out)?.len() != response.retained_bytes {
        return Err(ModelInstallError::StorageUnavailable);
    }
    let start = response.write_from;
    out.set_len(start)
        .and_then(|()| out.seek(SeekFrom::Start(start)))
        .map_err(|_| ModelInstallError::StorageUnavailable)?;
    active_bytes.store(start, Ordering::Relaxed);
    let mut written = start;
    while let Some(chunk) = response
        .body
        .chunk()
        .await
        .map_err(|_| ModelInstallError::DownloadFailed)?
    {
        if cancel.load(Ordering::Acquire) {
            return Err(ModelInstallError::Cancelled);
        }
        written = written.saturating_add(chunk.len() as u64);
        if written > response.size {
            return Err(ModelInstallError::SizeMismatch);
        }
        out.write_all(&chunk)
            .map_err(|_| ModelInstallError::StorageUnavailable)?;
        active_bytes.store(written, Ordering::Relaxed);
    }
    if written != response.size {
        return Err(ModelInstallError::SizeMismatch);
    }
    Ok(())
}
