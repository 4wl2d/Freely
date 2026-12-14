//! Bind the chosen answer provider once. Every source uses the same request
//! budget and the same credential interaction policy for the whole meeting.

use super::pipe_closed;
use anyhow::{Context, Result};
use freely_app::{desktop_answer_factory, ProviderFactory};
use freely_desktop::grok_build::DesktopGrokBuild;
use freely_llm::macos_keychain::{KeychainCredentialStore, KeychainInteraction};
use freely_llm::{
    desktop_api_keychain, desktop_custom_answer_keychain, mac_grok_receipts_clear,
    CustomAnswerConnection, DesktopApiAnswerConnection, GrokBuildError, GrokBuildRuntime,
    GrokMacRetirement, LlmError, LlmEventStream, LlmProviding, LlmRequest, OAuthTokenClient,
    SelectedLlmProvider, SharedRequestBudget, SubscriptionClientConfiguration, XaiConfiguration,
};
use freely_mac_host::local::require_grok_session_role;
use freely_mac_host::protocol::{write_message, SessionEvent, GROK_RETIREMENT_UNCONFIRMED};
use freely_storage::{AppPreferences, ConnectionMethod, DesktopSettings};
use objc2::rc::autoreleasepool;
use objc2_foundation::{NSBundle, NSString};
use std::future::Future;
use std::io;
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Default)]
pub(super) struct SessionGrokRetirement {
    groups: GrokMacRetirement,
    announced: AtomicBool,
}

impl SessionGrokRetirement {
    fn announce(&self) -> io::Result<GrokMacRetirement> {
        write_message(&mut io::stdout(), &SessionEvent::GrokRetirementPending)?;
        self.announced.store(true, Ordering::Release);
        Ok(self.groups.clone())
    }

    pub(super) async fn cancel_preparation(&self, opening: impl Future) {
        if self.announced.load(Ordering::Acquire) {
            // The selected Grok catalog owns its native group until it retires.
            // Keep polling it after cancellation so it can confirm that exit.
            self.groups.cancel_preparation();
            let _ = opening.await;
        }
    }

    pub(super) fn confirm(&self) -> Result<()> {
        if self.announced.load(Ordering::Acquire) {
            anyhow::ensure!(self.groups.seal(), GROK_RETIREMENT_UNCONFIRMED);
            pipe_closed(write_message(
                &mut io::stdout(),
                &SessionEvent::GrokRetirementConfirmed,
            ))?;
        }
        Ok(())
    }
}

pub(super) struct AnswerConnections<'a> {
    pub(super) executable: &'a Path,
    pub(super) directory: &'a Path,
    pub(super) keychain: Arc<KeychainInteraction>,
    pub(super) retirement: &'a SessionGrokRetirement,
}

impl AnswerConnections<'_> {
    pub(super) async fn desktop(
        &self,
        settings: &DesktopSettings,
        plan: Option<Arc<dyn LlmProviding>>,
        budget: Arc<SharedRequestBudget>,
    ) -> Result<ProviderFactory> {
        if let Some(plan) = plan {
            return Ok(bound_provider(plan));
        }
        if let Some(selected) = &settings.grok_build_answer {
            let role = require_grok_session_role().context(GROK_RETIREMENT_UNCONFIRMED)?;
            // Acquire the session role before checking whether previous groups retired.
            anyhow::ensure!(
                mac_grok_receipts_clear(self.directory).context(GROK_RETIREMENT_UNCONFIRMED)?,
                GROK_RETIREMENT_UNCONFIRMED
            );
            let grok = DesktopGrokBuild::installed(self.directory.to_path_buf())?
                .with_mac_meeting_ownership(
                    self.retirement.announce()?,
                    self.executable.to_path_buf(),
                    self.directory.to_path_buf(),
                    role,
                );
            let provider = grok
                .bind_selected_provider_with_preferences(selected, &settings.preferences.ai, budget)
                .await?;
            return Ok(bound_provider(Arc::new(provider)));
        }
        if let Some(selected) = &settings.custom_answer {
            let credentials =
                desktop_custom_answer_keychain(&selected.endpoint, Some(self.keychain.clone()));
            let connection = CustomAnswerConnection::new(&selected.endpoint, credentials)?;
            let provider =
                connection.meeting_provider(selected, budget, &settings.preferences.ai)?;
            return Ok(bound_provider(provider));
        }
        let api = settings.api_answer.as_ref().map(|answer| {
            let store = desktop_api_keychain(answer).with_interaction(self.keychain.clone());
            (
                DesktopApiAnswerConnection::for_saved(answer, Arc::new(store)),
                answer.model.clone(),
            )
        });
        Ok(desktop_answer_factory(settings.local_answer.clone(), api))
    }

    /// The preview uses its original xAI settings and its own Keychain namespace.
    pub(super) fn preview(
        &self,
        preferences: &AppPreferences,
        bundle: &Path,
    ) -> Result<(ProviderFactory, bool)> {
        let keychain_interaction = self.keychain.clone();
        let method = preferences.connection_method;
        let grok_build_connected = preferences.grok_build_connected;
        let client_id = if method == ConnectionMethod::Subscription {
            if preferences.subscription_client_id.is_empty() {
                bundled_client_id(bundle)
            } else {
                preferences.subscription_client_id.clone()
            }
        } else {
            String::new()
        };
        let use_grok_build = method == ConnectionMethod::Subscription && client_id.is_empty();
        let grok_retirement = if use_grok_build && grok_build_connected {
            Some(self.retirement.announce()?)
        } else {
            None
        };
        let credentials = KeychainCredentialStore::default_xai();
        let credentials = Arc::new(credentials.with_interaction(keychain_interaction.clone()));
        let grok_workspace = self.directory.join("GrokRuns");
        let factory: ProviderFactory = Arc::new(move |ai, budget, grok_build| {
            let configuration = XaiConfiguration::from(ai);
            let provider = match (method, grok_build, &grok_retirement) {
                (ConnectionMethod::ApiKey, _, _) => {
                    SelectedLlmProvider::build(credentials.clone(), false, configuration, budget)
                }
                (ConnectionMethod::Subscription, true, None) => {
                    Err(GrokBuildError::SignInRequired.into())
                }
                (ConnectionMethod::Subscription, true, Some(retirement)) => {
                    GrokBuildRuntime::installed_in(grok_workspace.clone())
                        .map(|runtime| {
                            SelectedLlmProvider::with_grok_runtime(
                                runtime.with_mac_retirement(retirement.clone()),
                                configuration,
                                budget,
                            )
                        })
                        .map_err(LlmError::from)
                }
                (ConnectionMethod::Subscription, false, _) => {
                    OAuthTokenClient::with_keychain_interaction(
                        SubscriptionClientConfiguration {
                            client_id: client_id.clone(),
                            ..Default::default()
                        },
                        keychain_interaction.clone(),
                    )
                    .map(|client| {
                        SelectedLlmProvider::build_subscription(
                            Arc::new(client),
                            configuration,
                            budget,
                        )
                    })
                    .map_err(LlmError::from)
                }
            };
            match provider {
                Ok(provider) => Arc::new(provider),
                Err(error) => Arc::new(UnavailableProvider(error)),
            }
        });
        Ok((factory, use_grok_build))
    }
}

fn bound_provider(provider: Arc<dyn LlmProviding>) -> ProviderFactory {
    Arc::new(move |_, _, _| provider.clone())
}

fn bundled_client_id(bundle: &Path) -> String {
    autoreleasepool(|_| {
        NSBundle::bundleWithPath(&NSString::from_str(&bundle.to_string_lossy()))
            .and_then(|bundle| {
                bundle.objectForInfoDictionaryKey(&NSString::from_str("FreelyOAuthClientID"))
            })
            .and_then(|value| value.downcast::<NSString>().ok())
            .map(|value| value.to_string())
            .unwrap_or_default()
    })
}

struct UnavailableProvider(LlmError);

impl LlmProviding for UnavailableProvider {
    fn stream(
        &self,
        _request: LlmRequest,
    ) -> Pin<Box<dyn Future<Output = Result<LlmEventStream, LlmError>> + Send + '_>> {
        Box::pin(async { Err(self.0.clone()) })
    }

    fn cancel_all(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async {})
    }
}
