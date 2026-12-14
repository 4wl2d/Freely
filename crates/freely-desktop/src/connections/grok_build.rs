use freely_llm::{
    GrokBuildAccount, GrokBuildError, GrokBuildProvider, GrokBuildRuntime, LlmError, LlmEvent,
    LlmProviding, LlmRequest, SharedRequestBudget, XaiConfiguration,
};
use freely_storage::{
    AiPreferences, ApiAnswerSettings, CustomAnswerSettings, DesktopSettings, DesktopSettingsStore,
    DesktopSettingsWriter, GrokBuildAnswerSettings, PreferencesError, XaiReasoningEffort,
};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum DesktopGrokBuildError {
    #[error(transparent)]
    Settings(#[from] PreferencesError),
    #[error(transparent)]
    Connection(#[from] GrokBuildError),
    #[error(transparent)]
    Response(#[from] LlmError),
    #[error("The selected answer connection changed. Review it and try again.")]
    SelectionChanged,
    #[error("Grok Build did not finish the fixed sample with the expected text.")]
    VerificationFailed,
    #[error("Reload answer settings to confirm the saved Grok Build selection.")]
    ReloadRequired,
}

/// Uses a separate Freely account profile managed by the installed Grok Build CLI.
/// A failure never changes the model, account, or billing route. Provider
/// usage and any account-enabled additional charges apply to the sample.
pub struct DesktopGrokBuild {
    store: DesktopSettingsStore,
    runtime: GrokBuildRuntime,
}

/// A successful synthetic test. A UI may drop the proof if its request expired.
pub struct VerifiedGrokBuildModel {
    settings_path: PathBuf,
    before: DesktopSettings,
    selection: GrokBuildAnswerSettings,
}

pub struct DesktopGrokBuildCommit {
    pub settings: DesktopSettings,
    pub retired_api: Option<ApiAnswerSettings>,
    pub retired_custom: Option<CustomAnswerSettings>,
}

impl DesktopGrokBuild {
    /// Find the default native install. This reads the installation path only.
    pub fn installed(directory: PathBuf) -> Result<Self, DesktopGrokBuildError> {
        let runtime = GrokBuildRuntime::desktop_installation(directory.clone())?;
        Ok(Self {
            store: DesktopSettingsStore::new(directory),
            runtime,
        })
    }

    #[cfg(target_os = "macos")]
    pub fn with_mac_meeting_ownership(
        mut self,
        retirement: freely_llm::GrokMacRetirement,
        helper: PathBuf,
        directory: PathBuf,
        role: std::fs::File,
    ) -> Self {
        self.runtime = self.runtime.with_mac_retirement(retirement);
        self.with_mac_launch_gate(helper, directory, role)
    }

    #[cfg(target_os = "macos")]
    pub fn with_mac_launch_gate(
        mut self,
        helper: PathBuf,
        directory: PathBuf,
        role: std::fs::File,
    ) -> Self {
        self.runtime = self.runtime.with_mac_launch_gate(helper, directory, role);
        self
    }

    #[cfg(target_os = "windows")]
    pub fn installed_with_owned_workspace(
        directory: PathBuf,
        workspace: PathBuf,
    ) -> Result<Self, DesktopGrokBuildError> {
        let mut client = Self::installed(directory)?;
        client.runtime.temporary_root = workspace;
        Ok(client)
    }

    /// Invoke the official client's browser login only for an explicit sign-in
    /// action. The CLI owns the credentials.
    pub async fn sign_in(&self) -> Result<Vec<String>, DesktopGrokBuildError> {
        Ok(plan_models(self.runtime.desktop_sign_in().await?))
    }

    /// Read the exact first-party IDs available to the signed-in account.
    pub async fn models(&self) -> Result<Vec<String>, DesktopGrokBuildError> {
        Ok(plan_models(self.runtime.account(true).await?))
    }

    /// Perform a short synthetic text request, as the user explicitly selected,
    /// and persist the exact model after a writer-locked route recheck.
    pub async fn verify_and_select_model(&self, model: &str) -> Result<(), DesktopGrokBuildError> {
        let proof = self.verify_model(model).await?;
        self.commit_verified_model(proof)?;
        Ok(())
    }

    /// Run the fixed usage-bearing sample without changing Desktop settings.
    pub async fn verify_model(
        &self,
        model: &str,
    ) -> Result<VerifiedGrokBuildModel, DesktopGrokBuildError> {
        let before = self.store.read_existing()?;
        self.require_available(model).await?;

        let mut config = configuration(model, &before.preferences.ai);
        config.normal_deadline = SAMPLE_TIMEOUT;
        config.normal_output_tokens = 32;
        let provider = self.provider(config, Arc::default());
        verify_sample(&provider).await?;

        Ok(VerifiedGrokBuildModel {
            settings_path: self.store.file_path().to_path_buf(),
            before,
            selection: GrokBuildAnswerSettings {
                model: model.to_owned(),
            },
        })
    }

    /// Persist a verified selection after a writer-locked route recheck.
    pub fn commit_verified_model(
        &self,
        proof: VerifiedGrokBuildModel,
    ) -> Result<DesktopGrokBuildCommit, DesktopGrokBuildError> {
        if proof.settings_path != self.store.file_path() {
            return Err(DesktopGrokBuildError::SelectionChanged);
        }
        let mut writer = self.store.open_writer()?;
        let mut current = self.store.read_existing()?;
        if !proof.before.same_answer_routes(&current) {
            return Err(DesktopGrokBuildError::SelectionChanged);
        }
        let retired_api = current.api_answer.clone();
        let retired_custom = current
            .custom_answer
            .clone()
            .filter(|answer| answer.endpoint.auth.credential_id().is_some());
        current.select_grok_build_answer(Some(proof.selection))?;
        Ok(DesktopGrokBuildCommit {
            settings: save_and_readback(&mut writer, &self.store, &current)?,
            retired_api,
            retired_custom,
        })
    }

    /// Resolve a meeting's explicitly selected route. The CLI must confirm that
    /// its current subscription still offers the saved exact model.
    pub async fn bind_selected_provider(
        &self,
        expected: &GrokBuildAnswerSettings,
        budget: Arc<SharedRequestBudget>,
    ) -> Result<GrokBuildProvider, DesktopGrokBuildError> {
        let current = self.read_selected(expected)?;
        self.bind_selected_provider_with_preferences(expected, &current.preferences.ai, budget)
            .await
    }

    /// Bind the provider to the AI configuration frozen by the meeting owner.
    pub async fn bind_selected_provider_with_preferences(
        &self,
        expected: &GrokBuildAnswerSettings,
        preferences: &AiPreferences,
        budget: Arc<SharedRequestBudget>,
    ) -> Result<GrokBuildProvider, DesktopGrokBuildError> {
        if self.read_selected(expected)?.preferences.ai != *preferences {
            return Err(DesktopGrokBuildError::SelectionChanged);
        }
        self.require_available(&expected.model).await?;
        if self.read_selected(expected)?.preferences.ai != *preferences {
            return Err(DesktopGrokBuildError::SelectionChanged);
        }
        Ok(self.provider(configuration(&expected.model, preferences), budget))
    }

    /// Stop selecting this account profile as the Freely answer route.
    pub fn disconnect(
        &self,
        expected: &GrokBuildAnswerSettings,
    ) -> Result<(), DesktopGrokBuildError> {
        Self::disconnect_saved(&self.store, expected)?;
        Ok(())
    }

    /// Remove Freely's saved selection even if the CLI was removed or signed out.
    pub fn disconnect_saved(
        store: &DesktopSettingsStore,
        expected: &GrokBuildAnswerSettings,
    ) -> Result<DesktopSettings, DesktopGrokBuildError> {
        let mut writer = store.open_writer()?;
        let mut current = store.read_existing()?;
        if current.grok_build_answer.as_ref() != Some(expected) {
            return Err(DesktopGrokBuildError::SelectionChanged);
        }
        current.select_grok_build_answer(None)?;
        save_and_readback(&mut writer, store, &current)
    }

    async fn require_available(&self, exact_model: &str) -> Result<(), DesktopGrokBuildError> {
        if !GrokBuildAnswerSettings::supports_model(exact_model)
            || !self
                .models()
                .await?
                .iter()
                .any(|model| model == exact_model)
        {
            return Err(GrokBuildError::ModelUnavailable.into());
        }
        Ok(())
    }

    fn read_selected(
        &self,
        expected: &GrokBuildAnswerSettings,
    ) -> Result<DesktopSettings, DesktopGrokBuildError> {
        let current = self.store.read_existing()?;
        if current.grok_build_answer.as_ref() != Some(expected) {
            return Err(DesktopGrokBuildError::SelectionChanged);
        }
        Ok(current)
    }

    fn provider(
        &self,
        config: XaiConfiguration,
        budget: Arc<SharedRequestBudget>,
    ) -> GrokBuildProvider {
        GrokBuildProvider::new(self.runtime.clone(), config, budget)
    }
}

fn save_and_readback(
    writer: &mut DesktopSettingsWriter<'_>,
    store: &DesktopSettingsStore,
    expected: &DesktopSettings,
) -> Result<DesktopSettings, DesktopGrokBuildError> {
    let save = writer.save(expected);
    let current = store
        .read_existing()
        .map_err(|_| DesktopGrokBuildError::ReloadRequired)?;
    match (save, expected.same_answer_routes(&current)) {
        (Ok(()), true) => Ok(current),
        (Err(error), false) => Err(error.into()),
        _ => Err(DesktopGrokBuildError::ReloadRequired),
    }
}

const SAMPLE_TIMEOUT: Duration = Duration::from_secs(25);
const SAMPLE_MARKER: &str = "FREELY_READY";

fn plan_models(account: GrokBuildAccount) -> Vec<String> {
    let mut available = Vec::new();
    for model in account.models {
        if GrokBuildAnswerSettings::supports_model(&model) && !available.contains(&model) {
            available.push(model);
        }
    }
    available
}

fn configuration(model: &str, preferences: &AiPreferences) -> XaiConfiguration {
    XaiConfiguration {
        model: model.to_owned(),
        // Some included plans fix these models to medium effort.
        reasoning_effort: XaiReasoningEffort::Medium,
        max_retries: 0,
        ..XaiConfiguration::from(preferences)
    }
}

async fn verify_sample(provider: &GrokBuildProvider) -> Result<(), DesktopGrokBuildError> {
    let proof = tokio::time::timeout(SAMPLE_TIMEOUT, async {
        let mut output = provider
            .stream(LlmRequest::new(
                "Reply with the specified marker only, without punctuation or explanation.",
                "Reply with FREELY_READY.",
                60,
                "desktop-grok-build-test",
            ))
            .await?;
        let mut answer = String::new();
        while let Some(event) = output.recv().await {
            match event? {
                LlmEvent::TextDelta(text) if text.len() <= 256 - answer.len() => {
                    answer.push_str(&text)
                }
                LlmEvent::Completed => return Ok(answer.trim() == SAMPLE_MARKER),
                LlmEvent::TextDelta(_) | LlmEvent::Incomplete(_) => break,
                _ => {}
            }
        }
        Ok::<_, LlmError>(false)
    })
    .await;
    provider.cancel_all().await;
    match proof {
        Ok(Ok(true)) => Ok(()),
        Ok(Err(error)) => Err(error.into()),
        _ => Err(DesktopGrokBuildError::VerificationFailed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_catalog_keeps_only_exact_listed_first_party_ids() {
        let account = GrokBuildAccount::parse(
            "You are logged in with grok.com.\nAvailable models:\n * claude-opus-5\n - auto\n - grok-4.7\n - GROK-4.6\n - composer-2.5\n - grok-4.7",
        )
        .unwrap();
        assert_eq!(plan_models(account), ["grok-4.7", "composer-2.5"]);
    }

    #[test]
    fn catalog_text_cannot_supply_the_subscription_status_line() {
        let account = GrokBuildAccount::parse(
            "You are logged in with an API key.\nAvailable models:\n * grok-4.7 (You are logged in with grok.com.)",
        );
        assert_eq!(account, Err(GrokBuildError::SignInRequired));
    }

    #[test]
    fn model_proof_cannot_overwrite_a_connection_selected_after_verification() {
        let root = tempfile::tempdir().unwrap();
        let client = DesktopGrokBuild {
            store: DesktopSettingsStore::new(root.path()),
            runtime: GrokBuildRuntime::new(
                root.path().join("unavailable-client"),
                root.path().join("auth.json"),
                root.path().join("runs"),
            ),
        };
        let proof = VerifiedGrokBuildModel {
            settings_path: client.store.file_path().to_path_buf(),
            before: DesktopSettings::default(),
            selection: GrokBuildAnswerSettings {
                model: "grok-4.7".into(),
            },
        };
        let mut changed = DesktopSettings::default();
        changed.api_answer = Some(ApiAnswerSettings::new(
            freely_storage::ApiAnswerProvider::Xai,
            "grok-4.7".into(),
        ));
        client.store.open_writer().unwrap().save(&changed).unwrap();
        assert!(matches!(
            client.commit_verified_model(proof),
            Err(DesktopGrokBuildError::SelectionChanged)
        ));
        assert_eq!(client.store.read_existing().unwrap(), changed);
        assert!(matches!(
            DesktopGrokBuild::disconnect_saved(
                &client.store,
                &GrokBuildAnswerSettings {
                    model: "grok-4.7".into()
                }
            ),
            Err(DesktopGrokBuildError::SelectionChanged)
        ));
        assert_eq!(client.store.read_existing().unwrap(), changed);
    }
}
