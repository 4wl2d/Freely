//! Private native owner/child bootstrap used by the hosted panel smoke command.

use super::display_share_control::{
    private_panel_client, private_panel_listener, random_nonce, valid_nonce,
};
use super::panel_process::{owned, PanelProcess};
use anyhow::{ensure, Context, Result};
use freely_storage::{DesktopSettingsStore, DisplayShareStore};
use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::windows::named_pipe::{NamedPipeClient, NamedPipeServer};
use tokio::runtime::{Builder, Handle};
use tokio::time::{sleep, timeout_at, Instant};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{ERROR_PIPE_BUSY, ERROR_PIPE_NOT_CONNECTED, HANDLE};
use windows::Win32::Storage::FileSystem::{MoveFileExW, FILE_SHARE_READ, MOVEFILE_WRITE_THROUGH};
use windows::Win32::System::Pipes::{GetNamedPipeClientProcessId, GetNamedPipeServerProcessId};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_ACCESS_RIGHTS, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};

pub(super) const HOSTED_SMOKE_FLAG: &str = "--hosted-panel-smoke-test";
const PREFIX: &str = r"\\.\pipe\Freely.Desktop.Panel.";
const TIMEOUT: Duration = Duration::from_secs(30);
const MAX_PATH_UNITS: usize = 32_767;
pub(super) const HELLO: [u8; 5] = *b"FPB\x01H";
const START: [u8; 5] = *b"FPB\x01S";
pub(super) const READY: [u8; 5] = *b"FPB\x01R";
const RETIRE: [u8; 5] = *b"FPB\x01T";
const RETIRING: [u8; 5] = *b"FPB\x01D";
const FINISH: [u8; 5] = *b"FPB\x01F";

pub(super) fn run_host(mut args: impl Iterator<Item = OsString>) -> Result<()> {
    let report = PathBuf::from(args.next().context("missing hosted panel smoke report")?);
    ensure!(
        valid_report_path(&report) && args.next().is_none(),
        "--hosted-panel-smoke-test requires exactly one absolute new report path"
    );
    // Canonicalizing the existing parent preserves Win32 long-path support
    // when the host publishes the new filename with MoveFileExW.
    let report_name = report
        .file_name()
        .context("missing hosted panel report filename")?;
    let report = report
        .parent()
        .context("missing hosted panel report directory")?
        .canonicalize()?
        .join(report_name);
    let directory = DesktopSettingsStore::default_directory()?;
    // Keep the same lease as direct smoke from before spawn through verified
    // child exit. The child never opens the profile, audio, or a settings writer.
    let owner = DisplayShareStore::open(&directory)?;
    ensure!(
        !owner.mode().is_hidden(),
        "display sharing prevents the hosted panel smoke test"
    );
    let executable = std::env::current_exe()?.canonicalize()?;
    let _image = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ.0)
        .open(&executable)
        .context("pinning the installed Windows panel executable")?;
    let nonce = random_nonce()?;
    let staged = StagedReport::new(&report, &nonce)?;
    let runtime = Builder::new_current_thread().enable_all().build()?;
    let deadline = Instant::now() + TIMEOUT;
    let (child, pipe, handshake) = runtime.block_on(async {
        let mut pipe = private_panel_listener(&pipe_name(&nonce))?;
        let child = PanelProcess::start_hosted_smoke(&executable, &nonce, std::process::id())?;
        let handshake = timeout_at(deadline, async {
            accept_child(&mut pipe, &child).await?;
            host_roundtrip(&mut pipe, &staged.file).await
        })
        .await
        .context("hosted panel bootstrap or retirement timed out")
        .and_then(|result| result);
        Ok::<_, anyhow::Error>((child, pipe, handshake))
    })?;
    let finished = handshake
        .and_then(|()| child.wait_for_success(deadline.saturating_duration_since(Instant::now())));
    if let Err(error) = finished {
        child
            .stop_failed_bootstrap()
            .with_context(|| format!("{error:#}"))?;
        return Err(error);
    }
    // Keep the server handle open until the child can consume FINISH.
    drop(pipe);
    staged.publish(&report)?;
    drop(owner);
    Ok(())
}

struct StagedReport {
    directory: PathBuf,
    file: PathBuf,
}

impl StagedReport {
    fn new(destination: &Path, nonce: &str) -> Result<Self> {
        ensure!(
            !destination.try_exists()?,
            "hosted panel smoke report already exists"
        );
        let directory = destination
            .parent()
            .context("missing hosted panel report directory")?
            .join(format!(".freely-panel-smoke-{nonce}"));
        let file = directory.join("report.json");
        ensure!(
            valid_report_path(&file),
            "hosted panel smoke staging path is too long"
        );
        std::fs::create_dir(&directory)
            .context("creating the hosted panel smoke staging directory")?;
        Ok(Self { directory, file })
    }

    fn publish(&self, destination: &Path) -> Result<()> {
        let old: Vec<u16> = self.file.as_os_str().encode_wide().chain([0]).collect();
        let new: Vec<u16> = destination.as_os_str().encode_wide().chain([0]).collect();
        // The host publishes only after its child exited successfully. Omit
        // MOVEFILE_REPLACE_EXISTING so a competing export cannot be overwritten.
        unsafe {
            MoveFileExW(
                PCWSTR(old.as_ptr()),
                PCWSTR(new.as_ptr()),
                MOVEFILE_WRITE_THROUGH,
            )
        }
        .context("publishing the hosted panel smoke report")?;
        Ok(())
    }
}

impl Drop for StagedReport {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.file);
        let _ = std::fs::remove_dir(&self.directory);
    }
}

pub(super) fn run_child(args: impl Iterator<Item = OsString>) -> Result<()> {
    let (nonce, parent_pid) = child_arguments(args)?;
    // The pipe remains registered to this runtime until the GPUI child exits.
    let runtime = Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()?;
    let deadline = Instant::now() + TIMEOUT;
    let (pipe, output) = runtime.block_on(async {
        timeout_at(deadline, async {
            let mut pipe = connect_host(&pipe_name(&nonce), parent_pid).await?;
            let output = receive_start(&mut pipe).await?;
            Ok::<_, anyhow::Error>((pipe, output))
        })
        .await
        .context("waiting for the private Windows panel owner")?
    })?;
    let _smoke_deadline = super::smoke::start_deadline()?;
    super::run_hosted_smoke(
        output,
        HostedSmokeControl {
            pipe,
            deadline,
            runtime: runtime.handle().clone(),
        },
    )
}

pub(super) fn child_arguments(mut args: impl Iterator<Item = OsString>) -> Result<(String, u32)> {
    let nonce = args
        .next()
        .and_then(|arg| arg.into_string().ok())
        .context("missing private panel channel")?;
    let parent_pid = args
        .next()
        .and_then(|arg| arg.into_string().ok())
        .and_then(|pid| pid.parse::<u32>().ok())
        .context("missing private panel owner")?;
    ensure!(
        valid_nonce(nonce.as_bytes())
            && parent_pid != 0
            && parent_pid != std::process::id()
            && args.next().is_none(),
        "invalid hosted panel bootstrap"
    );
    Ok((nonce, parent_pid))
}

pub(super) struct HostedSmokeControl {
    pipe: NamedPipeClient,
    deadline: Instant,
    runtime: Handle,
}

impl HostedSmokeControl {
    pub(super) async fn authorize_retirement(mut self) -> Result<()> {
        self.runtime
            .clone()
            .spawn(async move {
                timeout_at(self.deadline, retire_after_render(&mut self.pipe))
                    .await
                    .context("waiting for the owner to retire the panel")?
            })
            .await
            .context("the private panel control stopped")?
    }
}

pub(super) fn pipe_name(nonce: &str) -> String {
    format!("{PREFIX}{nonce}")
}

pub(super) async fn accept_child(pipe: &mut NamedPipeServer, child: &PanelProcess) -> Result<()> {
    let mut alive = tokio::time::interval(Duration::from_millis(100));
    loop {
        tokio::select! {
            connected = pipe.connect() => connected?,
            _ = alive.tick() => {
                ensure!(child.is_alive(), "the hosted panel exited before authentication");
                continue;
            }
        }
        let mut pid = 0;
        let client = unsafe { GetNamedPipeClientProcessId(HANDLE(pipe.as_raw_handle()), &mut pid) };
        if client.is_ok() && pid == child.pid() && child.is_alive() {
            return Ok(());
        }
        match pipe.disconnect() {
            Err(error) if error.raw_os_error() != Some(ERROR_PIPE_NOT_CONNECTED.0 as i32) => {
                return Err(error.into());
            }
            _ => {}
        }
        ensure!(
            child.is_alive(),
            "the hosted panel exited before authentication"
        );
    }
}

pub(super) async fn connect_host(name: &str, expected_pid: u32) -> Result<NamedPipeClient> {
    connect_host_process(name, expected_pid, PROCESS_QUERY_LIMITED_INFORMATION)
        .await
        .map(|(pipe, _owner)| pipe)
}

pub(super) async fn connect_host_process(
    name: &str,
    expected_pid: u32,
    access: PROCESS_ACCESS_RIGHTS,
) -> Result<(NamedPipeClient, OwnedHandle)> {
    let pipe = loop {
        match private_panel_client(name) {
            Ok(pipe) => break pipe,
            Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32) => {
                sleep(Duration::from_millis(30)).await;
            }
            Err(error) => return Err(error.into()),
        }
    };
    let mut actual_pid = 0;
    unsafe { GetNamedPipeServerProcessId(HANDLE(pipe.as_raw_handle()), &mut actual_pid) }?;
    ensure!(
        actual_pid == expected_pid,
        "unexpected private Windows panel owner"
    );
    let owner = owned(unsafe { OpenProcess(access, false, actual_pid) }?);
    let mut image = vec![0u16; MAX_PATH_UNITS];
    let mut units = image.len() as u32;
    unsafe {
        QueryFullProcessImageNameW(
            super::panel_process::handle(&owner),
            PROCESS_NAME_WIN32,
            PWSTR(image.as_mut_ptr()),
            &mut units,
        )
    }?;
    image.truncate(units as usize);
    let image = PathBuf::from(OsString::from_wide(&image)).canonicalize()?;
    ensure!(
        image == std::env::current_exe()?.canonicalize()?,
        "the private panel owner has a different executable"
    );
    Ok((pipe, owner))
}

async fn host_roundtrip(
    stream: &mut (impl AsyncRead + AsyncWrite + Unpin),
    report: &Path,
) -> Result<()> {
    expect_frame(stream, HELLO).await?;
    stream.write_all(&START).await?;
    let bytes: Vec<_> = report
        .as_os_str()
        .encode_wide()
        .flat_map(u16::to_le_bytes)
        .collect();
    stream.write_u32_le((bytes.len() / 2) as u32).await?;
    stream.write_all(&bytes).await?;
    expect_frame(stream, READY).await?;
    stream.write_all(&RETIRE).await?;
    expect_frame(stream, RETIRING).await?;
    stream.write_all(&FINISH).await?;
    Ok(())
}

async fn receive_start(stream: &mut (impl AsyncRead + AsyncWrite + Unpin)) -> Result<PathBuf> {
    stream.write_all(&HELLO).await?;
    expect_frame(stream, START).await?;
    let len = stream.read_u32_le().await? as usize;
    ensure!(
        (1..=MAX_PATH_UNITS).contains(&len),
        "invalid hosted panel report path length"
    );
    let mut bytes = vec![0; len * 2];
    stream.read_exact(&mut bytes).await?;
    let units: Vec<_> = bytes
        .chunks_exact(2)
        .map(|unit| u16::from_le_bytes([unit[0], unit[1]]))
        .collect();
    ensure!(!units.contains(&0), "invalid hosted panel report path");
    let path = PathBuf::from(OsString::from_wide(&units));
    ensure!(valid_report_path(&path), "invalid hosted panel report path");
    Ok(path)
}

async fn retire_after_render(stream: &mut (impl AsyncRead + AsyncWrite + Unpin)) -> Result<()> {
    stream.write_all(&READY).await?;
    expect_frame(stream, RETIRE).await?;
    stream.write_all(&RETIRING).await?;
    expect_frame(stream, FINISH).await
}

pub(super) async fn expect_frame(
    stream: &mut (impl AsyncRead + Unpin),
    expected: [u8; 5],
) -> Result<()> {
    let mut frame = [0u8; 5];
    stream.read_exact(&mut frame).await?;
    ensure!(frame == expected, "invalid private Windows panel handshake");
    Ok(())
}

fn valid_report_path(path: &Path) -> bool {
    path.is_absolute()
        && path.file_name().is_some()
        && path.as_os_str().encode_wide().count() <= MAX_PATH_UNITS
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::duplex;

    #[tokio::test]
    async fn owner_roundtrip_preserves_the_path_and_requires_render_before_retire() {
        let (mut owner, mut child) = duplex(64);
        let report = Path::new(r"C:\Freely Test\проверка панели.json");
        let child = async {
            let output = receive_start(&mut child).await.unwrap();
            assert_eq!(output, report);
            retire_after_render(&mut child).await.unwrap();
        };
        let (result, ()) = tokio::join!(host_roundtrip(&mut owner, report), child);
        result.unwrap();
    }

    #[tokio::test]
    async fn out_of_order_child_cannot_receive_retirement_authority() {
        let (mut owner, mut child) = duplex(64);
        child.write_all(&READY).await.unwrap();
        assert!(host_roundtrip(&mut owner, Path::new(r"C:\test.json"))
            .await
            .is_err());
        drop(owner);
        assert_eq!(child.read(&mut [0u8; 5]).await.unwrap(), 0);
    }

    #[test]
    fn staged_report_does_not_overwrite_a_concurrent_export() {
        let directory = tempfile::tempdir().unwrap();
        let report = directory.path().join("report.json");
        let staged = StagedReport::new(&report, "0123456789abcdef0123456789abcdef").unwrap();
        std::fs::write(&staged.file, b"smoke proof").unwrap();
        std::fs::write(&report, b"other export").unwrap();
        assert!(staged.publish(&report).is_err());
        assert_eq!(std::fs::read(&report).unwrap(), b"other export");
    }
}
