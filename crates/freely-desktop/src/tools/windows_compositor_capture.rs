//! A standalone recorder for a disposable Windows QA display.

#[cfg(not(target_os = "windows"))]
fn main() -> std::process::ExitCode {
    eprintln!("This recorder requires a native Windows QA client.");
    std::process::ExitCode::FAILURE
}

#[cfg(target_os = "windows")]
fn main() -> anyhow::Result<()> {
    recorder::run()
}

#[cfg(target_os = "windows")]
mod recorder {
    use anyhow::{ensure, Context, Result};
    use freely_desktop::clock::now_ns as clock_ns;
    use freely_platform_win::screen_capture::{
        capture_qa_compositor, qa_compositor_displays, CompositorSample, ScreenCrop, ScreenSize,
    };
    use freely_storage::DesktopSettingsStore;
    use serde::Serialize;
    use sha2::{Digest, Sha256};
    use std::fs::{self, OpenOptions};
    use std::io::{BufWriter, Write};
    use std::mem::size_of;
    use std::os::windows::{
        ffi::OsStrExt,
        fs::MetadataExt,
        io::{FromRawHandle, OwnedHandle},
    };
    use std::path::{Component, Path, PathBuf, Prefix};
    use std::time::Duration;
    use uuid::Uuid;
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::{LocalFree, HANDLE, HLOCAL};
    use windows::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        SDDL_REVISION_1,
    };
    use windows::Win32::Security::{
        GetTokenInformation, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
        SECURITY_MAX_SID_SIZE, TOKEN_QUERY, TOKEN_USER,
    };
    use windows::Win32::Storage::FileSystem::{
        CreateDirectoryW, GetDriveTypeW, GetVolumeInformationW, GetVolumePathNameW,
        FILE_ATTRIBUTE_REPARSE_POINT,
    };
    use windows::Win32::System::SystemInformation::{
        IMAGE_FILE_MACHINE, IMAGE_FILE_MACHINE_AMD64, IMAGE_FILE_MACHINE_ARM64,
        IMAGE_FILE_MACHINE_UNKNOWN,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, IsWow64Process2, OpenProcessToken};

    const BINARY: &str = "frames.bgra";
    const DRIVE_FIXED: u32 = 3;
    const FILE_PERSISTENT_ACLS: u32 = 8;

    pub fn run() -> Result<()> {
        let args = std::env::args().skip(1).collect::<Vec<_>>();
        match args.as_slice() {
            [flag] if flag == "--list-displays" => {
                for display in qa_compositor_displays()? {
                    println!("{display}");
                }
                return Ok(());
            }
            [flag] if flag == "--help" => {
                println!("windows_compositor_capture --list-displays");
                println!("windows_compositor_capture --record-qa-disposable-display DEVICE DISPLAY_WIDTH DISPLAY_HEIGHT X Y WIDTH HEIGHT SECONDS");
                return Ok(());
            }
            _ => {}
        }
        let [mode, display, display_width, display_height, x, y, width, height, seconds] =
            args.as_slice()
        else {
            anyhow::bail!(
                "Use --help. Recording requires an explicitly selected disposable QA display."
            );
        };
        ensure!(
            mode == "--record-qa-disposable-display",
            "Expected explicit QA display selection."
        );
        let crop = ScreenCrop {
            preview_size: ScreenSize {
                width: display_width.parse().context("physical display width")?,
                height: display_height.parse().context("physical display height")?,
            },
            x: x.parse().context("crop x")?,
            y: y.parse().context("crop y")?,
            width: width.parse().context("crop width")?,
            height: height.parse().context("crop height")?,
        };
        let seconds: u64 = seconds.parse().context("capture seconds")?;
        ensure!(
            (1..=20).contains(&seconds),
            "Capture duration must be 1–20 seconds."
        );
        check_native_architecture()?;
        let parent = private_profile_root()?;
        let start = clock_ns().context("Windows QPC is unavailable")?;
        let samples = capture_qa_compositor(display, crop, Duration::from_secs(seconds), || {
            println!("Recording the selected QA crop. Start the benchmark replay now.");
        })?;
        let end = clock_ns().context("Windows QPC is unavailable")?;
        ensure!(
            samples
                .iter()
                .all(|sample| (start..=end).contains(&sample.timestamp_ns)),
            "Compositor frame clock lies outside the recording bounds."
        );
        let directory = parent.join(format!("FreelyCompositorQA-{}", Uuid::new_v4()));
        create_user_only_directory(&directory)?;
        save_capture(&directory, display, crop, start, end, samples)?;
        println!("{}", directory.join("capture.json").display());
        Ok(())
    }

    #[derive(Serialize)]
    struct Artifact {
        path: &'static str,
        sha256: String,
    }

    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Frame {
        index: usize,
        display_host_ns: u64,
    }

    #[derive(Serialize)]
    struct Region {
        x: u32,
        y: u32,
        width: u32,
        height: u32,
    }

    #[derive(Serialize)]
    struct Dimensions {
        width: u32,
        height: u32,
    }

    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Receipt<'a> {
        schema_version: u8,
        method: &'static str,
        clock: &'static str,
        source: &'static str,
        architecture: &'static str,
        display: &'a str,
        display_size: Dimensions,
        pixel_format: &'static str,
        region: Region,
        recording_start_host_ns: u64,
        recording_end_host_ns: u64,
        capture: Artifact,
        frames: Vec<Frame>,
    }

    fn save_capture(
        directory: &Path,
        display: &str,
        crop: ScreenCrop,
        start: u64,
        end: u64,
        samples: Vec<CompositorSample>,
    ) -> Result<()> {
        let bytes = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(directory.join(BINARY))?;
        let mut raw = BufWriter::new(bytes);
        let mut sha = Sha256::new();
        let mut frames = Vec::with_capacity(samples.len());
        for (index, sample) in samples.into_iter().enumerate() {
            sha.update(&sample.frame.bgra);
            raw.write_all(&sample.frame.bgra)?;
            frames.push(Frame {
                index,
                display_host_ns: sample.timestamp_ns,
            });
        }
        raw.flush()?;
        raw.get_ref().sync_all()?;
        let receipt = Receipt {
            schema_version: 1,
            method: "composed_desktop",
            clock: "windows_qpc",
            source: "wgc_monitor",
            architecture: std::env::consts::ARCH,
            display,
            display_size: Dimensions {
                width: crop.preview_size.width,
                height: crop.preview_size.height,
            },
            pixel_format: "bgra8",
            region: Region {
                x: crop.x,
                y: crop.y,
                width: crop.width,
                height: crop.height,
            },
            recording_start_host_ns: start,
            recording_end_host_ns: end,
            capture: Artifact {
                path: BINARY,
                sha256: sha
                    .finalize()
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect(),
            },
            frames,
        };
        let mut metadata = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(directory.join("capture.json"))?;
        serde_json::to_writer_pretty(&mut metadata, &receipt)?;
        metadata.write_all(b"\n")?;
        metadata.sync_all()?;
        Ok(())
    }

    fn wide_path(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain(Some(0)).collect()
    }

    fn check_native_architecture() -> Result<()> {
        let expected = match std::env::consts::ARCH {
            "x86_64" => IMAGE_FILE_MACHINE_AMD64,
            "aarch64" => IMAGE_FILE_MACHINE_ARM64,
            _ => anyhow::bail!("Capture requires native Windows x64 or ARM64."),
        };
        let mut emulated = IMAGE_FILE_MACHINE::default();
        let mut native = IMAGE_FILE_MACHINE::default();
        unsafe { IsWow64Process2(GetCurrentProcess(), &mut emulated, Some(&mut native)) }?;
        ensure!(
            native == expected && emulated == IMAGE_FILE_MACHINE_UNKNOWN,
            "Capture requires a recorder built for the native Windows client."
        );
        Ok(())
    }

    fn private_profile_root() -> Result<PathBuf> {
        let desktop = DesktopSettingsStore::default_directory()?;
        let local = desktop
            .ancestors()
            .nth(2)
            .context("LocalAppData is unavailable")?;
        let mut components = local.components();
        let prefix = components.next().context("Missing Windows profile drive")?;
        ensure!(
            matches!(prefix, Component::Prefix(prefix)
                if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))),
            "QA evidence requires a local Windows profile drive."
        );
        let root = components.next().context("Missing Windows drive root")?;
        ensure!(
            root == Component::RootDir,
            "Windows profile path must be absolute."
        );
        let mut checked = PathBuf::from(prefix.as_os_str());
        checked.push(root.as_os_str());
        let wide = wide_path(&checked);
        ensure!(
            unsafe { GetDriveTypeW(PCWSTR(wide.as_ptr())) } == DRIVE_FIXED,
            "QA evidence requires a fixed local profile drive."
        );
        for component in components {
            ensure!(
                matches!(component, Component::Normal(_)),
                "Unexpected component in the Windows profile path."
            );
            checked.push(component.as_os_str());
            let metadata = fs::symlink_metadata(&checked)?;
            ensure!(
                metadata.is_dir()
                    && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0,
                "QA evidence requires a profile without redirected folders."
            );
        }

        let local = fs::canonicalize(checked)?;
        let wide = wide_path(&local);
        let mut volume = [0_u16; 512];
        unsafe { GetVolumePathNameW(PCWSTR(wide.as_ptr()), &mut volume) }?;
        let root = PCWSTR(volume.as_ptr());
        let mut flags = 0;
        unsafe { GetVolumeInformationW(root, None, None, None, Some(&mut flags), None) }?;
        ensure!(
            unsafe { GetDriveTypeW(root) } == DRIVE_FIXED && flags & FILE_PERSISTENT_ACLS != 0,
            "QA evidence requires a fixed local volume with persistent access controls."
        );
        Ok(local)
    }

    struct LocalAllocation(HLOCAL);

    impl Drop for LocalAllocation {
        fn drop(&mut self) {
            // SID strings and converted security descriptors are LocalAlloc-owned.
            unsafe { LocalFree(Some(self.0)) };
        }
    }

    fn current_sid() -> Result<String> {
        let mut token = HANDLE::default();
        unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }?;
        let _token_handle = unsafe { OwnedHandle::from_raw_handle(token.0) };
        const WORDS: usize =
            (size_of::<TOKEN_USER>() + SECURITY_MAX_SID_SIZE as usize).div_ceil(size_of::<usize>());
        let mut data = [0_usize; WORDS];
        let mut length = 0;
        unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                Some((&raw mut data).cast()),
                size_of::<[usize; WORDS]>() as u32,
                &mut length,
            )
        }?;
        ensure!(
            length >= size_of::<TOKEN_USER>() as u32,
            "Missing Windows user token SID."
        );
        let user = unsafe { &*data.as_ptr().cast::<TOKEN_USER>() };
        let mut sid = PWSTR::null();
        unsafe { ConvertSidToStringSidW(user.User.Sid, &mut sid) }?;
        let _sid_storage = LocalAllocation(HLOCAL(sid.0.cast()));
        Ok(unsafe { sid.to_string() }?)
    }

    fn create_user_only_directory(directory: &Path) -> Result<()> {
        let sid = current_sid()?;
        let sddl = format!("O:{sid}D:P(A;OICI;GA;;;{sid})");
        let wide = sddl.encode_utf16().chain(Some(0)).collect::<Vec<_>>();
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(wide.as_ptr()),
                SDDL_REVISION_1,
                &mut descriptor,
                None,
            )
        }?;
        let _descriptor = LocalAllocation(HLOCAL(descriptor.0));
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            ..Default::default()
        };
        let path = wide_path(directory);
        unsafe { CreateDirectoryW(PCWSTR(path.as_ptr()), Some(&attributes)) }?;
        Ok(())
    }
}
