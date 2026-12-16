//! Cloud speech editor. Only one state can own a pending review or a live
//! probe. Replacing the state cancels the job and releases temporary credentials.
mod probe;
mod publication;

use super::{text_field::TextField, SetupWindow};
use freely_desktop::cloud_speech::{
    chunked_speech_details, cloud_speech_credential_store, suggested_model, ChunkedSpeechDetails,
};
use freely_storage::{
    AudioPreferences, CloudSpeechProvider, CloudSpeechRegion, CloudSpeechSettings,
    CompatibleSpeechAuthentication, CompatibleSpeechEndpoint, DesktopSettings, InterfaceLanguage,
};
use gpui::{AppContext, Context, Entity, Subscription};
use probe::SpeechProbe;
use publication::publish_speech_selection;
use std::sync::Arc;
use tokio::task::AbortHandle;

pub(super) struct SpeechSetup {
    pub(super) provider: CloudSpeechProvider,
    pub(super) region: CloudSpeechRegion,
    pub(super) model: Entity<TextField>,
    pub(super) key: Entity<TextField>,
    pub(super) allow_saved_key: bool,
    pub(super) speech_locale: Entity<TextField>,
    pub(super) google_project: Entity<TextField>,
    pub(super) endpoint: Entity<TextField>,
    pub(super) authentication: Option<CompatibleSpeechAuthentication>,
    pub(super) error: Option<String>,
    verification: Verification,
    observed_endpoint: String,
    observed_google_project: String,
    _model_changes: Subscription,
    _key_changes: Subscription,
    _speech_locale_changes: Subscription,
    _google_project_changes: Subscription,
    _endpoint_changes: Subscription,
}

impl SpeechSetup {
    pub(super) fn editing(&self) -> bool {
        matches!(self.verification, Verification::Editing)
    }

    pub(super) fn verifying(&self) -> bool {
        matches!(self.verification, Verification::Checking(_))
    }

    pub(super) fn checking_azure_key(&self) -> bool {
        matches!(&self.verification, Verification::Checking(job) if job.check == SpeechCheck::AzureCredentials)
    }

    pub(super) fn review(&self) -> Option<&ChunkedTestReview> {
        match &self.verification {
            Verification::Review(review) => Some(review),
            _ => None,
        }
    }

    fn review_chunked_test(&mut self, probe: SpeechProbe, check: SpeechCheck) {
        match chunked_speech_details(&probe.settings) {
            Ok(details) => {
                self.error = None;
                self.verification = Verification::Review(Box::new(ChunkedTestReview {
                    details,
                    check,
                    probe,
                }));
            }
            Err(error) => self.error = Some(error.to_string()),
        }
    }

    pub(super) fn saved_key_matches_scope(
        &self,
        saved: Option<&CloudSpeechSettings>,
        cx: &Context<SetupWindow>,
    ) -> bool {
        let Some(saved) = saved.filter(|saved| {
            saved.requires_credential()
                && saved.provider == self.provider
                && saved.region == self.region
        }) else {
            return false;
        };
        if let Some(endpoint) = &saved.compatible_endpoint {
            return self.authentication == Some(endpoint.authentication)
                && CompatibleSpeechEndpoint::new(
                    self.endpoint.read(cx).value(),
                    endpoint.authentication,
                )
                .as_ref()
                    == Some(endpoint);
        }
        saved
            .google_project
            .as_deref()
            .is_none_or(|project| self.google_project.read(cx).value() == project)
    }
}

#[derive(Default)]
enum Verification {
    #[default]
    Editing,
    Review(Box<ChunkedTestReview>),
    Checking(SpeechJob),
}

impl Verification {
    fn cancel_review(&mut self) {
        if matches!(self, Self::Review(_)) {
            *self = Self::Editing;
        }
    }

    fn take_review(&mut self, expected: SpeechCheck) -> Option<SpeechProbe> {
        if !matches!(self, Self::Review(review) if review.check == expected) {
            return None;
        }
        let Self::Review(review) = std::mem::take(self) else {
            return None;
        };
        Some(review.probe)
    }

    fn owns(&self, token: &Arc<()>) -> bool {
        matches!(self, Self::Checking(job) if Arc::ptr_eq(&job.token, token))
    }
}

struct SpeechJob {
    token: Arc<()>,
    abort: AbortHandle,
    check: SpeechCheck,
}

impl Drop for SpeechJob {
    fn drop(&mut self) {
        self.abort.abort();
    }
}

pub(super) struct ChunkedTestReview {
    pub(super) details: ChunkedSpeechDetails,
    check: SpeechCheck,
    probe: SpeechProbe,
}

impl ChunkedTestReview {
    pub(super) fn azure_key_needed(&self) -> bool {
        self.check == SpeechCheck::AzureCredentials
    }

    pub(super) fn speech_language(&self) -> Option<String> {
        freely_desktop::cloud_speech::recognition_language(
            &self.probe.settings,
            &self.probe.speech_language,
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SpeechCheck {
    Connection,
    AzureCredentials,
}

pub(super) fn exact_locale(settings: &CloudSpeechSettings) -> Option<&str> {
    settings
        .locale
        .as_deref()
        .or(settings.aws_language_code.as_deref())
}

pub(super) struct SpeechConsent {
    pub(super) settings: CloudSpeechSettings,
    pub(super) audio: AudioPreferences,
}

impl SpeechConsent {
    pub(super) fn matches(&self, selected: &DesktopSettings) -> bool {
        selected.cloud_speech.as_ref() == Some(&self.settings)
            && selected.preferences.audio == self.audio
    }
}

impl SetupWindow {
    pub(super) fn open_speech_setup(&mut self, cx: &mut Context<Self>) {
        if self.display_ui_hidden()
            || self.answer_setup.is_some()
            || self.chatgpt_settings.is_some()
            || self.grok_build_settings.is_some()
            || self.pending_plan_start.is_some()
            || self.speech_consent.is_some()
            || self.speech_setup.is_some()
        {
            return;
        }
        let Some(desktop) = self.desktop.as_mut().filter(|desktop| desktop.is_idle()) else {
            return;
        };
        match desktop.settings_store.read_existing() {
            Ok(settings) => desktop.settings = settings,
            Err(error) => {
                desktop.error = Some(error.to_string());
                cx.notify();
                return;
            }
        }
        let saved = desktop.settings.cloud_speech.as_ref();
        let provider = saved.map_or(CloudSpeechProvider::Deepgram, |saved| saved.provider);
        let region = saved.map_or(CloudSpeechRegion::Global, |saved| saved.region);
        let model = saved
            .map(|saved| saved.model.clone())
            .unwrap_or_else(|| suggested_model(provider).to_owned());
        let model = cx.new(|cx| TextField::endpoint(model, cx));
        let key = new_credential_field(provider, cx);
        let speech_locale = saved.and_then(exact_locale).unwrap_or_default().to_owned();
        let speech_locale = cx.new(|cx| TextField::endpoint(speech_locale, cx));
        let observed_google_project = saved
            .and_then(|saved| saved.google_project.clone())
            .unwrap_or_default();
        let project = observed_google_project.clone();
        let google_project = cx.new(|cx| TextField::endpoint(project, cx));
        let saved_endpoint = saved.and_then(|saved| saved.compatible_endpoint.as_ref());
        let authentication = saved_endpoint.map(|endpoint| endpoint.authentication);
        let endpoint =
            saved_endpoint.map_or_else(String::new, |endpoint| endpoint.url().to_owned());
        let observed_endpoint = endpoint.clone();
        let endpoint = cx.new(|cx| TextField::speech_endpoint(endpoint, cx));
        let model_changes = cx.observe(&model, |_, _, cx| cx.notify());
        let key_changes = cx.observe(&key, |_, _, cx| cx.notify());
        let speech_locale_changes = cx.observe(&speech_locale, |_, _, cx| cx.notify());
        let google_project_changes = cx.observe(&google_project, |this, field, cx| {
            if let Some(editor) = this.speech_setup.as_mut().filter(|editor| {
                editor.google_project.entity_id() == field.entity_id()
                    && editor.provider == CloudSpeechProvider::GoogleCloudSpeech
            }) {
                let project = field.read(cx).value();
                if editor.observed_google_project != project {
                    editor.observed_google_project = project.to_owned();
                    editor.key.update(cx, |key, cx| key.set(String::new(), cx));
                    editor.verification = Verification::Editing;
                }
            }
            cx.notify();
        });
        let endpoint_changes = cx.observe(&endpoint, |this, field, cx| {
            if let Some(editor) = this.speech_setup.as_mut().filter(|editor| {
                editor.endpoint.entity_id() == field.entity_id()
                    && editor.provider == CloudSpeechProvider::OpenAiCompatibleTranscription
            }) {
                let endpoint = field.read(cx).value();
                if editor.observed_endpoint != endpoint {
                    editor.observed_endpoint = endpoint.to_owned();
                    editor.key.update(cx, |key, cx| key.set(String::new(), cx));
                    editor.verification = Verification::Editing;
                }
            }
            cx.notify();
        });
        self.speech_setup = Some(SpeechSetup {
            provider,
            region,
            model,
            key,
            allow_saved_key: true,
            speech_locale,
            google_project,
            endpoint,
            authentication,
            error: None,
            verification: Verification::Editing,
            observed_endpoint,
            observed_google_project,
            _model_changes: model_changes,
            _key_changes: key_changes,
            _speech_locale_changes: speech_locale_changes,
            _google_project_changes: google_project_changes,
            _endpoint_changes: endpoint_changes,
        });
        cx.notify();
    }

    pub(super) fn close_speech_setup(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.speech_setup.take() {
            editor
                .key
                .update(cx, |field, cx| field.set(String::new(), cx));
            cx.notify();
        }
    }

    pub(super) fn choose_speech_provider(
        &mut self,
        provider: CloudSpeechProvider,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self
            .speech_setup
            .as_mut()
            .filter(|editor| editor.editing() && editor.provider != provider)
        else {
            return;
        };
        let saved = self
            .desktop
            .as_ref()
            .and_then(|desktop| desktop.settings.cloud_speech.as_ref())
            .filter(|saved| saved.provider == provider);
        editor.provider = provider;
        editor.region = saved.map_or_else(
            || {
                if provider == CloudSpeechProvider::OpenAiCompatibleTranscription {
                    CloudSpeechRegion::CustomEndpoint
                } else {
                    CloudSpeechRegion::Global
                }
            },
            |saved| saved.region,
        );
        editor.error = None;
        editor.model.update(cx, |field, cx| {
            field.set(
                saved.map_or_else(
                    || suggested_model(provider).into(),
                    |saved| saved.model.clone(),
                ),
                cx,
            )
        });
        editor.speech_locale.update(cx, |field, cx| {
            field.set(
                saved.and_then(exact_locale).unwrap_or_default().to_owned(),
                cx,
            )
        });
        editor.observed_google_project = saved
            .and_then(|saved| saved.google_project.clone())
            .unwrap_or_default();
        editor.google_project.update(cx, |field, cx| {
            field.set(editor.observed_google_project.clone(), cx)
        });
        let endpoint = saved.and_then(|saved| saved.compatible_endpoint.as_ref());
        editor.authentication = endpoint.map(|endpoint| endpoint.authentication);
        editor.observed_endpoint =
            endpoint.map_or_else(String::new, |endpoint| endpoint.url().to_owned());
        editor.endpoint.update(cx, |field, cx| {
            field.set(editor.observed_endpoint.clone(), cx)
        });
        editor
            .key
            .update(cx, |field, cx| field.set(String::new(), cx));
        let key = new_credential_field(provider, cx);
        editor._key_changes = cx.observe(&key, |_, _, cx| cx.notify());
        editor.key = key;
        cx.notify();
    }

    pub(super) fn choose_speech_region(
        &mut self,
        region: CloudSpeechRegion,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self
            .speech_setup
            .as_mut()
            .filter(|editor| editor.editing() && editor.provider.regions().contains(&region))
        else {
            return;
        };
        if editor.region != region {
            editor
                .key
                .update(cx, |field, cx| field.set(String::new(), cx));
        }
        editor.region = region;
        editor.error = None;
        cx.notify();
    }

    pub(super) fn choose_speech_authentication(
        &mut self,
        authentication: CompatibleSpeechAuthentication,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.speech_setup.as_mut().filter(|editor| {
            editor.editing()
                && editor.provider == CloudSpeechProvider::OpenAiCompatibleTranscription
                && editor.authentication != Some(authentication)
        }) else {
            return;
        };
        editor.authentication = Some(authentication);
        editor.error = None;
        editor.key.update(cx, |key, cx| key.set(String::new(), cx));
        cx.notify();
    }

    pub(super) fn use_saved_speech_key(&mut self, field: gpui::EntityId, cx: &mut Context<Self>) {
        if self.display_ui_hidden() {
            return;
        }
        let Some(desktop) = self.desktop.as_ref().filter(|desktop| desktop.is_idle()) else {
            return;
        };
        let Some(editor) = self.speech_setup.as_mut().filter(|editor| editor.editing()) else {
            return;
        };
        if editor.key.entity_id() == field
            && !editor.key.read(cx).has_secret()
            && editor.saved_key_matches_scope(desktop.settings.cloud_speech.as_ref(), cx)
        {
            // Re-enable only the explicit saved-key option. A separate action
            // still owns verification and any approval to send test audio.
            editor.allow_saved_key = true;
            editor.error = None;
            cx.notify();
        }
    }

    pub(super) fn verify_speech_setup(&mut self, cx: &mut Context<Self>) {
        if self.display_ui_hidden() {
            return;
        }
        let Some(desktop) = self.desktop.as_ref().filter(|desktop| desktop.is_idle()) else {
            return;
        };
        let Some(editor) = self.speech_setup.as_mut().filter(|editor| editor.editing()) else {
            return;
        };
        let probe = match SpeechProbe::from_editor(editor, &desktop.settings, cx) {
            Ok(probe) => probe,
            Err(error) => {
                editor.error = Some(error);
                cx.notify();
                return;
            }
        };
        if probe.settings.provider.is_chunked() {
            let check = if probe.settings.provider == CloudSpeechProvider::AzureFast {
                SpeechCheck::AzureCredentials
            } else {
                SpeechCheck::Connection
            };
            editor.review_chunked_test(probe, check);
            cx.notify();
        } else {
            self.start_speech_probe(probe, SpeechCheck::Connection, cx);
        }
    }

    pub(super) fn cancel_chunked_test(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.speech_setup.as_mut() {
            editor.verification.cancel_review();
            cx.notify();
        }
    }

    pub(super) fn confirm_chunked_test(&mut self, cx: &mut Context<Self>) {
        self.run_reviewed_chunked_test(SpeechCheck::Connection, cx);
    }

    pub(super) fn check_azure_speech_key(&mut self, cx: &mut Context<Self>) {
        self.run_reviewed_chunked_test(SpeechCheck::AzureCredentials, cx);
    }

    fn run_reviewed_chunked_test(&mut self, check: SpeechCheck, cx: &mut Context<Self>) {
        if self.display_ui_hidden() {
            return;
        }
        if let Some(probe) = self
            .speech_setup
            .as_mut()
            .and_then(|editor| editor.verification.take_review(check))
        {
            self.start_speech_probe(probe, check, cx);
        }
    }

    fn start_speech_probe(
        &mut self,
        probe: SpeechProbe,
        check: SpeechCheck,
        cx: &mut Context<Self>,
    ) {
        let Some(desktop) = self.desktop.as_ref().filter(|desktop| desktop.is_idle()) else {
            return;
        };
        let Some(editor) = self.speech_setup.as_mut().filter(|editor| editor.editing()) else {
            return;
        };
        if !SpeechProbe::fields_match(&probe.settings, editor, cx) {
            editor.error = Some("The speech connection changed. Verify the current fields.".into());
            cx.notify();
            return;
        }
        if let Err(error) = probe.check_committed_scope(&desktop.settings_store) {
            editor.error = Some(error.to_string());
            cx.notify();
            return;
        }
        editor.error = None;
        let expected = probe.settings.clone();
        let checked_saved_route = probe.checked_saved_route().cloned();
        let language = desktop.settings.interface_language;
        let job = desktop.runtime.spawn(probe.verify(check));
        let token = Arc::new(());
        editor.verification = Verification::Checking(SpeechJob {
            token: token.clone(),
            abort: job.abort_handle(),
            check,
        });
        cx.spawn(async move |this, cx| {
            let mut rejected = None;
            let result = match job.await {
                Ok(result) => result.map_err(|error| {
                    if error != freely_stt::CloudSpeechError::Authentication {
                        return error.to_string();
                    }
                    rejected = checked_saved_route;
                    match (expected.requires_credential(), language) {
                        (false, InterfaceLanguage::English) => "The server denied access without credentials. Check the URL or select API key and verify again.",
                        (false, InterfaceLanguage::Russian) => "Сервер отклонил запрос без авторизации. Проверьте адрес или выберите ключ API и повторите проверку.",
                        (true, InterfaceLanguage::English) => "Could not authenticate. Check the credentials, region and account permissions, then verify again.",
                        (true, InterfaceLanguage::Russian) => "Ошибка авторизации. Проверьте данные, регион и права аккаунта, затем повторите проверку.",
                    }.to_owned()
                }),
                Err(_) => Err("Speech connection verification was interrupted.".into()),
            };
            let _ = this.update(cx, |this, cx| {
                this.complete_probe(&token, &expected, check, result, rejected, cx);
            });
        })
        .detach();
        cx.notify();
    }

    fn complete_probe(
        &mut self,
        token: &Arc<()>,
        expected: &CloudSpeechSettings,
        check: SpeechCheck,
        result: Result<SpeechProbe, String>,
        rejected: Option<CloudSpeechSettings>,
        cx: &mut Context<Self>,
    ) {
        if !self
            .speech_setup
            .as_ref()
            .is_some_and(|editor| editor.verification.owns(token))
        {
            return;
        }
        if self.display_ui_hidden() {
            self.close_speech_setup(cx);
            return;
        }
        let Some(editor) = self.speech_setup.as_mut() else {
            return;
        };
        editor.verification = Verification::Editing;
        cx.notify();
        if !SpeechProbe::fields_match(expected, editor, cx) {
            editor.error = Some("The speech connection changed. Verify the current fields.".into());
            return;
        }
        let Some(desktop) = self.desktop.as_mut().filter(|desktop| desktop.is_idle()) else {
            return;
        };
        let verified = match result {
            Ok(verified) => verified,
            Err(error) => {
                if rejected.is_some() && rejected == desktop.settings.cloud_speech {
                    desktop.rejected_speech = rejected;
                }
                editor.error = Some(error);
                return;
            }
        };
        if check == SpeechCheck::AzureCredentials {
            // A successful key check must return to review before audio can be sent.
            editor.review_chunked_test(verified, SpeechCheck::Connection);
            return;
        }
        match verified.publish(&desktop.settings_store, &mut desktop.settings) {
            Ok(cleanup_error) => {
                desktop.rejected_speech = None;
                desktop.error = cleanup_error.map(|_| {
                    "The saved speech connection changed. The previous key could not be removed.".into()
                });
                self.close_speech_setup(cx);
            }
            Err(error) => editor.error = Some(error.to_string()),
        }
    }

    pub(super) fn use_local_speech(&mut self, cx: &mut Context<Self>) {
        let Some(desktop) = self.desktop.as_mut().filter(|desktop| desktop.is_idle()) else {
            return;
        };
        let Some(editor) = self.speech_setup.as_mut().filter(|editor| editor.editing()) else {
            return;
        };
        let previous = desktop.settings.cloud_speech.clone();
        match publish_speech_selection(
            &desktop.settings_store,
            &mut desktop.settings,
            previous.as_ref(),
            None,
            None,
            cloud_speech_credential_store,
        ) {
            Ok(cleanup_error) => {
                desktop.rejected_speech = None;
                desktop.error = cleanup_error.map(|_| {
                    "Local speech is selected. The previous speech API key could not be removed.".into()
                });
                self.close_speech_setup(cx);
                self.prepare_model(false, cx);
            }
            Err(error) => editor.error = Some(error.to_string()),
        }
        cx.notify();
    }
}

fn new_credential_field(
    provider: CloudSpeechProvider,
    cx: &mut Context<SetupWindow>,
) -> Entity<TextField> {
    if provider == CloudSpeechProvider::AwsTranscribe {
        cx.new(TextField::aws_iam_credentials)
    } else {
        cx.new(TextField::secret)
    }
}
