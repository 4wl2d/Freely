//! Subscription account discovery and login. Freely verifies the CLI's auth
//! path but never reads the credential or falls back to the default profile.

use super::process::process_error;
#[cfg(not(target_os = "windows"))]
use super::workspace::create_subdirectory;
use super::{CachedAccount, GrokBuildRuntime};
use crate::{jobs::RequestOutput, GrokBuildError, LlmError};
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrokBuildAccount {
    pub models: Vec<String>,
}

impl GrokBuildAccount {
    pub fn parse(output: &str) -> Result<Self, GrokBuildError> {
        let mut subscription = false;
        let mut models = Vec::new();
        for line in output.lines().map(str::trim) {
            if line == "You are logged in with grok.com." {
                subscription = true;
            } else if line.starts_with("You are logged in with ") {
                // Conflicting billing identities must never enable a plan.
                return Err(GrokBuildError::SignInRequired);
            } else if let Some(model) = line
                .strip_prefix("* ")
                .or_else(|| line.strip_prefix("- "))
                .and_then(|rest| rest.split_whitespace().next())
            {
                models.push(model.to_owned());
            }
        }
        if !subscription {
            return Err(GrokBuildError::SignInRequired);
        }
        if models.is_empty() {
            return Err(GrokBuildError::InvalidResponse);
        }
        Ok(Self { models })
    }
}

impl GrokBuildRuntime {
    pub(super) async fn require_model(
        &self,
        session: &str,
        model: &str,
        deadline: Instant,
        output: Option<&RequestOutput>,
    ) -> Result<(), LlmError> {
        // Refresh a stale catalogue once if the selected model isn't present.
        for refresh in [false, true] {
            let account = self
                .account_for(Some(session), refresh, deadline, output)
                .await?;
            if account.models.iter().any(|id| id == model) {
                return Ok(());
            }
        }
        Err(GrokBuildError::ModelUnavailable.into())
    }

    pub async fn account(&self, force_refresh: bool) -> Result<GrokBuildAccount, GrokBuildError> {
        self.account_for(
            None,
            force_refresh,
            Instant::now() + Duration::from_secs(20),
            None,
        )
        .await
        .map_err(process_error)
    }

    async fn account_for(
        &self,
        session: Option<&str>,
        force_refresh: bool,
        deadline: Instant,
        output: Option<&RequestOutput>,
    ) -> Result<GrokBuildAccount, LlmError> {
        self.check_desktop_account(true)?;
        let deadline = deadline.min(Instant::now() + Duration::from_secs(20));
        let _lookup = tokio::select! {
            biased;
            _ = self.wait_for_cancellation(output) => return Err(LlmError::Cancelled),
            result = tokio::time::timeout_at(deadline.into(), self.account_lookup.lock()) => {
                result.map_err(|_| GrokBuildError::TimedOut)?
            }
        };
        if !force_refresh {
            if let Some(cached) = self.cached_account.lock().as_ref() {
                if cached.session.as_deref() == session {
                    return Ok(cached.account.clone());
                }
            }
        }
        self.invalidate_model_cache();
        let mut collected = Vec::<u8>::new();
        let code = self
            .run_with_cancellation(&["models".to_string()], deadline, output, |line| {
                if collected.len() + line.len() >= 64 * 1_024 {
                    return Err(GrokBuildError::InvalidResponse.into());
                }
                collected.extend_from_slice(line);
                collected.push(b'\n');
                Ok(())
            })
            .await?;
        if code != 0 {
            return Err(GrokBuildError::SignInRequired.into());
        }
        let text = std::str::from_utf8(&collected).map_err(|_| GrokBuildError::InvalidResponse)?;
        let acc = GrokBuildAccount::parse(text)?;
        *self.cached_account.lock() = Some(CachedAccount {
            session: session.map(str::to_string),
            account: acc.clone(),
        });
        Ok(acc)
    }

    /// Start the official client's subscription sign-in when the user selects Connect Grok.
    pub async fn sign_in(&self) -> Result<GrokBuildAccount, GrokBuildError> {
        self.sign_in_with(&["login".into(), "--oauth".into()]).await
    }

    /// The current native CLI documents browser OAuth as the default for login.
    pub async fn desktop_sign_in(&self) -> Result<GrokBuildAccount, GrokBuildError> {
        self.prepare_desktop_account()?;
        self.sign_in_with(&["login".into()]).await
    }

    fn prepare_desktop_account(&self) -> Result<(), GrokBuildError> {
        if !self.desktop_account {
            return Ok(());
        }
        let directory = self
            .auth_file
            .parent()
            .ok_or(GrokBuildError::RequestFailed)?;
        if matches!(fs::symlink_metadata(directory), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
        {
            #[cfg(target_os = "windows")]
            crate::credentials::windows_private::prepare_private_directory(directory)
                .map_err(|_| GrokBuildError::RequestFailed)?;
            #[cfg(not(target_os = "windows"))]
            if create_subdirectory(directory).is_err() && fs::symlink_metadata(directory).is_err() {
                return Err(GrokBuildError::RequestFailed);
            }
        }
        self.check_desktop_account(false)
    }

    pub(super) fn check_desktop_account(&self, signed_in: bool) -> Result<(), GrokBuildError> {
        if !self.desktop_account {
            return Ok(());
        }
        // The CLI owns the auth file. Freely only checks the location and
        // permissions, then selects it through GROK_AUTH_PATH. Every child
        // still gets a temporary GROK_HOME for config and session data.
        let directory = self
            .auth_file
            .parent()
            .ok_or(GrokBuildError::RequestFailed)?;
        let metadata =
            desktop_account_metadata(directory)?.ok_or(GrokBuildError::SignInRequired)?;
        if !metadata.is_dir() {
            return Err(GrokBuildError::RequestFailed);
        }
        #[cfg(target_os = "windows")]
        crate::credentials::windows_private::verify_private_directory(directory)
            .map_err(|_| GrokBuildError::RequestFailed)?;
        match desktop_account_metadata(&self.auth_file)? {
            Some(file) if file.is_file() => {
                #[cfg(target_os = "windows")]
                crate::credentials::windows_private::verify_unshared_file(&self.auth_file)
                    .map_err(|_| GrokBuildError::RequestFailed)?;
                Ok(())
            }
            None if signed_in => Err(GrokBuildError::SignInRequired),
            None => Ok(()),
            Some(_) => Err(GrokBuildError::RequestFailed),
        }
    }

    async fn sign_in_with(&self, args: &[String]) -> Result<GrokBuildAccount, GrokBuildError> {
        let code = self
            .run_process(args, Duration::from_secs(600), |_| Ok(()))
            .await?;
        self.invalidate_model_cache();
        if code != 0 {
            return Err(GrokBuildError::SignInFailed);
        }
        self.account(true).await
    }
}

fn desktop_account_metadata(path: &Path) -> Result<Option<fs::Metadata>, GrokBuildError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if private_desktop_account_entry(&metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        _ => Err(GrokBuildError::RequestFailed),
    }
}

fn private_desktop_account_entry(metadata: &fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return false;
    }
    #[cfg(unix)]
    {
        metadata.mode() & 0o077 == 0
            && metadata.uid() == unsafe { libc::geteuid() }
            && (!metadata.is_file() || metadata.nlink() == 1)
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::MetadataExt;
        use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0
    }
    #[cfg(not(any(unix, target_os = "windows")))]
    {
        false
    }
}

#[cfg(all(test, any(unix, target_os = "windows")))]
mod tests {
    use super::super::workspace::write_private_file;
    use super::*;

    #[test]
    fn desktop_requires_its_own_cli_credentials_in_ephemeral_workspaces() {
        let root = tempfile::tempdir().unwrap();
        let default_home = root.path().join(".grok");
        fs::create_dir(&default_home).unwrap();
        let default_auth = default_home.join("auth.json");
        write_private_file(&default_auth, b"default-profile-marker").unwrap();

        let data = root.path().join("Desktop");
        fs::create_dir(&data).unwrap();
        let runtime = GrokBuildRuntime::with_desktop_account(root.path().join("grok"), &data);
        assert!(matches!(
            runtime.check_desktop_account(true),
            Err(GrokBuildError::SignInRequired)
        ));
        runtime.prepare_desktop_account().unwrap();
        assert!(matches!(
            runtime.check_desktop_account(true),
            Err(GrokBuildError::SignInRequired)
        ));
        write_private_file(&runtime.auth_file, b"desktop-profile-marker").unwrap();
        runtime.check_desktop_account(true).unwrap();

        let inherited = [
            (
                "GROK_AUTH_PATH".to_string(),
                default_auth.display().to_string(),
            ),
            ("GROK_HOME".to_string(), default_home.display().to_string()),
            ("XAI_API_KEY".to_string(), "test-key".to_string()),
        ]
        .into();
        let run = runtime.create_temp_workspace().unwrap();
        let run_home = run.path.join("home");
        let env =
            GrokBuildRuntime::sanitized_environment(&run_home, &runtime.auth_file, &inherited);
        assert_eq!(
            env.get("GROK_AUTH_PATH"),
            Some(&runtime.auth_file.display().to_string())
        );
        assert_eq!(env.get("GROK_HOME"), Some(&run_home.display().to_string()));
        assert!(!env.contains_key("XAI_API_KEY"));
        assert!(!run_home.join("auth.json").exists());
        drop(run);
        assert_eq!(fs::read(default_auth).unwrap(), b"default-profile-marker");
        assert_eq!(
            fs::read(&runtime.auth_file).unwrap(),
            b"desktop-profile-marker"
        );
    }

    #[cfg(unix)]
    #[test]
    fn desktop_rejects_a_credential_link_to_the_default_profile() {
        let root = tempfile::tempdir().unwrap();
        let runtime = GrokBuildRuntime::with_desktop_account(root.path().join("grok"), root.path());
        runtime.prepare_desktop_account().unwrap();
        let default_auth = root.path().join("default-auth.json");
        write_private_file(&default_auth, b"default-profile-marker").unwrap();
        std::os::unix::fs::symlink(default_auth, &runtime.auth_file).unwrap();
        assert!(matches!(
            runtime.check_desktop_account(true),
            Err(GrokBuildError::RequestFailed)
        ));
        assert!(matches!(
            runtime.prepare_desktop_account(),
            Err(GrokBuildError::RequestFailed)
        ));
    }

    #[test]
    fn desktop_account_cannot_share_its_auth_file_with_another_profile() {
        let root = tempfile::tempdir().unwrap();
        let runtime = GrokBuildRuntime::with_desktop_account(root.path().join("grok"), root.path());
        runtime.prepare_desktop_account().unwrap();
        let original = root.path().join("other-auth.json");
        write_private_file(&original, b"fixture").unwrap();
        fs::hard_link(&original, &runtime.auth_file).unwrap();

        assert_eq!(
            runtime.check_desktop_account(true),
            Err(GrokBuildError::RequestFailed)
        );
        assert_eq!(
            runtime.prepare_desktop_account(),
            Err(GrokBuildError::RequestFailed)
        );
        assert_eq!(fs::read(original).unwrap(), b"fixture");
    }
}
