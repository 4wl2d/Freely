//! Private per-request storage. Staged files are removed on early return.
//! macOS defers cleanup if it cannot confirm that the CLI group retired.

#[cfg(target_os = "macos")]
use super::macos::receipts::MacGrokWorkspace;
use super::{GrokBuildRuntime, DISABLED_TOOLS, PROFILE_HEADER};
use crate::{GrokBuildError, LlmRequest, XaiConfiguration};
use base64::Engine as _;
use freely_diag::{DiagnosticLevel, DiagnosticName, DiagnosticScope};
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use uuid::Uuid;

impl GrokBuildRuntime {
    pub(super) fn create_temp_workspace(&self) -> Result<RunWorkspace, GrokBuildError> {
        let id = Uuid::new_v4();
        #[cfg(target_os = "macos")]
        let (path, ownership) = if let Some(gate) = &self.launch_gate {
            let (path, ownership) = MacGrokWorkspace::create(&gate.profile, id)
                .map_err(|_| GrokBuildError::RequestFailed)?;
            (path, Some(ownership))
        } else {
            (self.create_workspace_directory(id)?, None)
        };
        #[cfg(not(target_os = "macos"))]
        let path = self.create_workspace_directory(id)?;
        let dir = RunWorkspace {
            path,
            #[cfg(target_os = "macos")]
            removal_allowed: true,
            #[cfg(target_os = "macos")]
            ownership,
            #[cfg(target_os = "macos")]
            work_directory: None,
        };
        let config =
            b"[cli]\nauto_update = false\n[grok_com_config]\ndisable_api_key_auth = true\n";
        #[cfg(target_os = "macos")]
        let dir = {
            let mut dir = dir;
            if let Some(owner) = &dir.ownership {
                dir.work_directory = Some(
                    owner
                        .prepare(config)
                        .map_err(|_| GrokBuildError::RequestFailed)?,
                );
                return Ok(dir);
            }
            dir
        };
        let home = dir.path.join("home");
        let work = dir.path.join("work");
        create_subdirectory(&home)?;
        create_subdirectory(&work)?;
        write_private_file(&home.join("config.toml"), config)?;
        Ok(dir)
    }

    fn create_workspace_directory(&self, id: Uuid) -> Result<PathBuf, GrokBuildError> {
        let mut root_builder = fs::DirBuilder::new();
        root_builder.recursive(true);
        #[cfg(unix)]
        root_builder.mode(0o700);
        root_builder
            .create(&self.temporary_root)
            .map_err(|_| GrokBuildError::RequestFailed)?;
        if !fs::symlink_metadata(&self.temporary_root)
            .is_ok_and(|metadata| metadata.file_type().is_dir())
        {
            return Err(GrokBuildError::RequestFailed);
        }
        let root = self
            .temporary_root
            .canonicalize()
            .map_err(|_| GrokBuildError::RequestFailed)?;
        let dir = root.join(id.to_string());
        #[cfg(target_os = "windows")]
        crate::credentials::windows_private::create_temporary_directory(&dir)
            .map_err(|_| GrokBuildError::RequestFailed)?;
        #[cfg(not(target_os = "windows"))]
        create_subdirectory(&dir)?;

        Ok(dir)
    }
}

pub(super) struct RunWorkspace {
    pub(super) path: PathBuf,
    #[cfg(target_os = "macos")]
    pub(super) removal_allowed: bool,
    #[cfg(target_os = "macos")]
    pub(super) ownership: Option<MacGrokWorkspace>,
    #[cfg(target_os = "macos")]
    pub(super) work_directory: Option<std::fs::File>,
}

impl RunWorkspace {
    pub(super) fn stage_request(
        &self,
        request: &LlmRequest,
        config: &XaiConfiguration,
    ) -> Result<Vec<String>, GrokBuildError> {
        let profile = self.path.join("freely.md");
        self.write_payload(
            "freely.md",
            format!("{PROFILE_HEADER}{}", request.trusted_instructions).as_bytes(),
        )?;

        let mut blocks = vec![serde_json::json!({
            "type": "text",
            "text": request.selected_context,
        })];
        if let Some(ref img) = request.image {
            let b64 = base64::engine::general_purpose::STANDARD.encode(&img.bytes);
            blocks.push(serde_json::json!({
                "type": "image",
                "data": b64,
                "mimeType": img.format.mime_type(),
            }));
        }
        let prompt_path = self.path.join("prompt.json");
        let prompt_bytes =
            serde_json::to_vec(&blocks).map_err(|_| GrokBuildError::InvalidResponse)?;
        self.write_payload("prompt.json", &prompt_bytes)?;

        Ok(vec![
            "--agent".to_string(),
            profile.display().to_string(),
            "--verbatim".to_string(),
            "--disallowed-tools".to_string(),
            DISABLED_TOOLS.to_string(),
            "--deny".to_string(),
            "*".to_string(),
            "--no-subagents".to_string(),
            "--disable-web-search".to_string(),
            "--max-turns".to_string(),
            "1".to_string(),
            "--output-format".to_string(),
            "streaming-messages-json".to_string(),
            "--include-partial-messages".to_string(),
            "--model".to_string(),
            config.model.clone(),
            "--reasoning-effort".to_string(),
            config.reasoning_effort.raw_value().to_string(),
            "--prompt-file".to_string(),
            prompt_path.display().to_string(),
        ])
    }

    fn write_payload(&self, name: &str, bytes: &[u8]) -> Result<(), GrokBuildError> {
        #[cfg(target_os = "macos")]
        if let Some(owner) = &self.ownership {
            return owner
                .write_payload(name, bytes)
                .map_err(|_| GrokBuildError::RequestFailed);
        }
        write_private_file(&self.path.join(name), bytes)
    }
}

impl Drop for RunWorkspace {
    fn drop(&mut self) {
        #[cfg(target_os = "macos")]
        let cleanup = self.removal_allowed.then(|| match self.ownership.take() {
            Some(record) => record.reclaim(),
            None => fs::remove_dir_all(&self.path),
        });
        #[cfg(not(target_os = "macos"))]
        let cleanup = Some(fs::remove_dir_all(&self.path));
        if cleanup.is_some_and(|result| result.is_ok()) {
            return;
        }
        freely_diag::record(
            DiagnosticName::GrokWorkspaceCleanupIncomplete,
            DiagnosticLevel::Warning,
            DiagnosticScope::default(),
            &[],
            None,
        );
    }
}

pub(super) fn create_subdirectory(path: &Path) -> Result<(), GrokBuildError> {
    #[cfg(unix)]
    let result = fs::DirBuilder::new().mode(0o700).create(path);
    #[cfg(not(unix))]
    let result = fs::create_dir(path);
    result.map_err(|_| GrokBuildError::RequestFailed)
}

pub(super) fn write_private_file(path: &Path, bytes: &[u8]) -> Result<(), GrokBuildError> {
    use std::io::Write as _;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    options
        .open(path)
        .and_then(|mut file| file.write_all(bytes))
        .map_err(|_| GrokBuildError::RequestFailed)
}
