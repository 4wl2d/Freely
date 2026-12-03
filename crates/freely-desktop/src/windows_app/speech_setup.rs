use super::text_field::TextField;
use super::{Desktop, SetupWindow};
use freely_desktop::cloud_speech::{
    chunked_speech_details, cloud_speech_credential_store, normalize_aws_transcribe_credential,
    suggested_model, verify_azure_fast_credentials_with_key,
    verify_chunked_connection_with_synthetic_audio, verify_connection_with_credential,
    ChunkedSpeechDetails,
};
use freely_llm::{validate_credential, CredentialStoreError, CredentialStoring};
use freely_storage::{
    valid_aws_transcribe_language, AudioPreferences, CloudSpeechProvider, CloudSpeechRegion,
    CloudSpeechSettings, CompatibleSpeechAuthentication, CompatibleSpeechEndpoint, DesktopSettings,
    DesktopSettingsStore, InterfaceLanguage,
};
use gpui::{AppContext, Context, Entity, Subscription};
use std::sync::Arc;
use tokio::task::AbortHandle;
use zeroize::Zeroizing;

pub(super) struct SpeechSetup {
    pub(super) provider: CloudSpeechProvider,
    pub(super) region: CloudSpeechRegion,
    pub(super) model: Entity<TextField>,
    pub(super) key: Entity<TextField>,
    pub(super) speech_locale: Entity<TextField>,
    pub(super) google_project: Entity<TextField>,
    pub(super) endpoint: Entity<TextField>,
    pub(super) authentication: Option<CompatibleSpeechAuthentication>,
    pub(super) verifying: bool,
    pub(super) error: Option<String>,
    pub(super) chunked_review: Option<ChunkedTestReview>,
    job: Option<SpeechJob>,
    observed_endpoint: String,
    observed_google_project: String,
    _model_changes: Subscription,
    _key_changes: Subscription,
    _speech_locale_changes: Subscription,
    _google_project_changes: Subscription,
    _endpoint_changes: Subscription,
}

impl SpeechSetup {
    fn editing(&self) -> bool {
        !self.verifying && self.chunked_review.is_none()
    }

    fn cancel_probe(&mut self) {
        if let Some(job) = self.job.take() {
            job.abort.abort();
        }
        self.verifying = false;
    }

    pub(super) fn checking_azure_key(&self) -> bool {
        self.job
            .as_ref()
            .is_some_and(|job| job.check == SpeechCheck::AzureCredentials)
    }

    pub(super) fn saved_aws_scope<'a>(
        &self,
        saved: Option<&'a CloudSpeechSettings>,
    ) -> Option<&'a CloudSpeechSettings> {
        saved.filter(|saved| {
            self.provider == CloudSpeechProvider::AwsTranscribe
                && saved.provider == self.provider
                && saved.region == self.region
        })
    }
}

impl Drop for SpeechSetup {
    fn drop(&mut self) {
        self.cancel_probe();
    }
}

struct SpeechJob {
    token: Arc<()>,
    abort: AbortHandle,
    check: SpeechCheck,
}

pub(super) struct ChunkedTestReview {
    pub(super) details: ChunkedSpeechDetails,
    pub(super) azure_key_needed: bool,
    probe: SpeechProbe,
}

impl ChunkedTestReview {
    pub(super) fn speech_language(&self) -> &str {
        exact_locale(&self.probe.settings).unwrap_or(&self.probe.speech_language)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SpeechCheck {
    Connection,
    AzureCredentials,
}

struct SpeechProbe {
    settings: CloudSpeechSettings,
    credential: ProbeCredential,
    speech_language: String,
    previous: Option<CloudSpeechSettings>,
}

impl SpeechProbe {
    fn fields_match(
        settings: &CloudSpeechSettings,
        editor: &SpeechSetup,
        cx: &Context<SetupWindow>,
    ) -> bool {
        editor.provider == settings.provider
            && editor.region == settings.region
            && editor.model.read(cx).value() == settings.model
            && exact_locale(settings)
                .is_none_or(|code| editor.speech_locale.read(cx).value() == code)
            && settings
                .google_project
                .as_deref()
                .is_none_or(|project| editor.google_project.read(cx).value() == project)
            && settings
                .compatible_endpoint
                .as_ref()
                .is_none_or(|endpoint| {
                    editor.authentication == Some(endpoint.authentication)
                        && CompatibleSpeechEndpoint::new(
                            editor.endpoint.read(cx).value(),
                            endpoint.authentication,
                        )
                        .as_ref()
                            == Some(endpoint)
                })
            && !editor.key.read(cx).has_secret()
    }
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

fn idle(desktop: &Desktop) -> bool {
    desktop.meeting.is_none() && !desktop.stopping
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
        let Some(desktop) = self.desktop.as_mut().filter(|desktop| idle(desktop)) else {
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
                    editor.cancel_probe();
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
                    editor.chunked_review = None;
                    editor.cancel_probe();
                }
            }
            cx.notify();
        });
        self.speech_setup = Some(SpeechSetup {
            provider,
            region,
            model,
            key,
            speech_locale,
            google_project,
            endpoint,
            authentication,
            verifying: false,
            error: None,
            chunked_review: None,
            job: None,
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
            .filter(|saved| {
                (provider == CloudSpeechProvider::AwsTranscribe
                    || provider.is_chunked()
                    || CloudSpeechProvider::REGIONAL_PROVIDERS.contains(&provider))
                    && saved.provider == provider
            });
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
        if editor.region != region
            && (editor.provider == CloudSpeechProvider::AwsTranscribe
                || CloudSpeechProvider::REGIONAL_PROVIDERS.contains(&editor.provider))
        {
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

    pub(super) fn verify_speech_setup(&mut self, cx: &mut Context<Self>) {
        if self.display_ui_hidden() {
            return;
        }
        let Some(desktop) = self.desktop.as_ref().filter(|desktop| idle(desktop)) else {
            return;
        };
        let Some(editor) = self.speech_setup.as_mut().filter(|editor| editor.editing()) else {
            return;
        };
        let localize = |english: &str, russian: &str| match desktop.settings.interface_language {
            InterfaceLanguage::English => english.to_owned(),
            InterfaceLanguage::Russian => russian.to_owned(),
        };
        let model = editor.model.read(cx).value();
        if model.is_empty()
            || model.len() > 256
            || model.trim() != model
            || model.chars().any(char::is_control)
        {
            editor.error = Some(localize(
                "Enter an exact transcription model ID.",
                "Введите точный идентификатор модели распознавания.",
            ));
            cx.notify();
            return;
        }
        let aws = editor.provider == CloudSpeechProvider::AwsTranscribe;
        let settings = if aws {
            let CloudSpeechRegion::AwsTranscribe(region) = editor.region else {
                return;
            };
            let language = editor.speech_locale.read(cx).value();
            if !valid_aws_transcribe_language(language) {
                editor.error = Some(localize(
                    "Enter an AWS speech language code, such as en-US.",
                    "Введите код языка речи AWS, например ru-RU.",
                ));
                cx.notify();
                return;
            }
            CloudSpeechSettings::new_aws(region, language.into(), model.into())
        } else if CloudSpeechProvider::REGIONAL_PROVIDERS.contains(&editor.provider) {
            let locale = editor.speech_locale.read(cx).value().to_owned();
            match editor.region {
                CloudSpeechRegion::GoogleCloudSpeech(region) => {
                    let project = editor.google_project.read(cx).value();
                    if editor.observed_google_project != project {
                        editor.observed_google_project = project.to_owned();
                        editor.key.update(cx, |key, cx| key.set(String::new(), cx));
                        editor.error = Some(localize(
                            "The Google project changed. Re-enter its OAuth access token.",
                            "Проект Google изменился. Заново введите токен доступа OAuth для этого проекта.",
                        ));
                        cx.notify();
                        return;
                    }
                    CloudSpeechSettings::new_google(region, project.into(), locale, model.into())
                }
                CloudSpeechRegion::AzureSpeech(region) => {
                    CloudSpeechSettings::new_azure_fast(region, locale)
                }
                CloudSpeechRegion::YandexSpeechKit(region) => {
                    CloudSpeechSettings::new_yandex(region, locale, model.into())
                }
                _ => return,
            }
        } else if editor.provider == CloudSpeechProvider::OpenAiCompatibleTranscription {
            let Some(authentication) = editor.authentication else {
                return;
            };
            let endpoint = editor.endpoint.read(cx).value();
            if editor.observed_endpoint != endpoint {
                editor.observed_endpoint = endpoint.to_owned();
                editor.key.update(cx, |key, cx| key.set(String::new(), cx));
                editor.error = Some(localize(
                    "The endpoint changed. Re-enter its API key if required.",
                    "Адрес изменился. Заново введите ключ API, если он нужен.",
                ));
                cx.notify();
                return;
            }
            let Some(endpoint) = CompatibleSpeechEndpoint::new(endpoint, authentication) else {
                editor.error = Some(localize(
                    "Enter the full HTTPS transcription URL, or an HTTP loopback address, ending in /audio/transcriptions.",
                    "Введите полный HTTPS-адрес распознавания или HTTP-адрес loopback с окончанием /audio/transcriptions.",
                ));
                cx.notify();
                return;
            };
            CloudSpeechSettings::new_openai_compatible(endpoint, model.into())
        } else {
            CloudSpeechSettings::new(editor.provider, editor.region, model.into())
        };
        if !settings.valid() || settings.provider != editor.provider {
            editor.error = Some(localize(
                "Check the exact model ID, speech locale, region, and project when required.",
                "Проверьте точный идентификатор модели, код языка, регион и, если требуется, проект.",
            ));
            cx.notify();
            return;
        }
        let problem = || {
            match settings.provider {
            CloudSpeechProvider::AwsTranscribe => localize(
                "Enter an IAM JSON object with accessKeyId and secretAccessKey. Include sessionToken for temporary credentials.",
                "Введите объект IAM в JSON с полями accessKeyId и secretAccessKey. Для временных данных добавьте sessionToken.",
            ),
            CloudSpeechProvider::GoogleCloudSpeech => localize(
                "Enter the OAuth access token for this Google Cloud project.",
                "Введите токен доступа OAuth для этого проекта Google Cloud.",
            ),
            _ => localize(
                "Enter the speech API key.",
                "Введите ключ API распознавания.",
            ),
        }
        };
        let key = editor.key.update(cx, |field, cx| field.take_secret(cx));
        let pending = if !takes_credential(&settings) {
            drop(key.map(Zeroizing::new));
            ProbeCredential::NoAuth
        } else if let Some(key) = key.map(Zeroizing::new) {
            let valid = if aws {
                normalize_aws_transcribe_credential(&key).map_err(|_| problem())
            } else {
                validate_credential(&key)
                    .map(|value| Zeroizing::new(value.to_owned()))
                    .map_err(|error| error.to_string())
            };
            match valid {
                Ok(key) => ProbeCredential::Entered(key),
                Err(error) => {
                    editor.error = Some(error);
                    cx.notify();
                    return;
                }
            }
        } else if let Some(saved) = editor.saved_aws_scope(desktop.settings.cloud_speech.as_ref()) {
            ProbeCredential::Saved(saved.clone())
        } else {
            editor.error = Some(problem());
            cx.notify();
            return;
        };
        let probe = SpeechProbe {
            settings,
            credential: pending,
            speech_language: desktop.settings.preferences.audio.speech_language.clone(),
            previous: desktop.settings.cloud_speech.clone(),
        };
        if probe.settings.provider.is_chunked() {
            match chunked_speech_details(&probe.settings) {
                Ok(details) => {
                    editor.error = None;
                    editor.chunked_review = Some(ChunkedTestReview {
                        details,
                        azure_key_needed: probe.settings.provider == CloudSpeechProvider::AzureFast,
                        probe,
                    });
                }
                Err(error) => editor.error = Some(error.to_string()),
            }
            cx.notify();
        } else {
            self.start_speech_probe(probe, SpeechCheck::Connection, cx);
        }
    }

    pub(super) fn cancel_chunked_test(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.speech_setup.as_mut() {
            editor.chunked_review = None;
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
        let Some(probe) = self
            .speech_setup
            .as_mut()
            .filter(|editor| {
                editor.chunked_review.as_ref().is_some_and(|review| {
                    review.azure_key_needed == (check == SpeechCheck::AzureCredentials)
                })
            })
            .and_then(|editor| editor.chunked_review.take())
            .map(|review| review.probe)
        else {
            return;
        };
        self.start_speech_probe(probe, check, cx);
    }

    fn start_speech_probe(
        &mut self,
        probe: SpeechProbe,
        check: SpeechCheck,
        cx: &mut Context<Self>,
    ) {
        let Some(desktop) = self.desktop.as_ref().filter(|desktop| idle(desktop)) else {
            return;
        };
        let Some(editor) = self.speech_setup.as_mut().filter(|editor| editor.editing()) else {
            return;
        };
        let SpeechProbe {
            settings,
            credential,
            speech_language,
            previous,
        } = probe;
        let verified_language = exact_locale(&settings)
            .is_none()
            .then(|| speech_language.clone());
        if !SpeechProbe::fields_match(&settings, editor, cx) {
            editor.error = Some("The speech connection changed. Verify the current fields.".into());
            cx.notify();
            return;
        }
        if settings.provider.is_chunked()
            || CloudSpeechProvider::REGIONAL_PROVIDERS.contains(&settings.provider)
        {
            match desktop.settings_store.read_existing() {
                Ok(current)
                    if current.cloud_speech == previous
                        && verified_language.as_deref().is_none_or(|language| {
                            current.preferences.audio.speech_language == language
                        }) => {}
                Ok(_) => {
                    editor.error = Some("The saved speech settings changed. Reopen the speech settings before sending a test.".into());
                    cx.notify();
                    return;
                }
                Err(error) => {
                    editor.error = Some(error.to_string());
                    cx.notify();
                    return;
                }
            }
        }
        editor.verifying = true;
        editor.error = None;
        let expected = settings.clone();
        let checked_language = speech_language.clone();
        let job = desktop.runtime.spawn(async move {
            let key = match credential {
                ProbeCredential::Entered(key) => Some(key),
                ProbeCredential::Saved(saved) => Some(
                    cloud_speech_credential_store(&saved)
                        .load()
                        .map_err(|_| freely_stt::CloudSpeechError::Authentication)?
                        .map(Zeroizing::new)
                        .ok_or(freely_stt::CloudSpeechError::Authentication)?,
                ),
                ProbeCredential::NoAuth => None,
            };
            let credential = key.as_deref().map(String::as_str);
            if check == SpeechCheck::AzureCredentials {
                verify_azure_fast_credentials_with_key(
                    &settings,
                    credential.ok_or(freely_stt::CloudSpeechError::Authentication)?,
                )
                .await?;
            } else if settings.provider.is_chunked() {
                verify_chunked_connection_with_synthetic_audio(
                    &settings,
                    &speech_language,
                    credential,
                )
                .await?;
            } else {
                verify_connection_with_credential(
                    &settings,
                    &speech_language,
                    credential.ok_or(freely_stt::CloudSpeechError::Authentication)?,
                )
                .await?;
            }
            Ok::<_, freely_stt::CloudSpeechError>((settings, key))
        });
        let token = Arc::new(());
        editor.job = Some(SpeechJob {
            token: token.clone(),
            abort: job.abort_handle(),
            check,
        });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |this, cx| {
                if this.display_ui_hidden() {
                    this.close_speech_setup(cx);
                    return;
                }
                let Some(editor) = this
                    .speech_setup
                    .as_mut()
                    .filter(|editor| editor.job.as_ref().is_some_and(|job| Arc::ptr_eq(&job.token, &token)))
                else {
                    return;
                };
                editor.verifying = false;
                editor.job = None;
                if !SpeechProbe::fields_match(&expected, editor, cx) {
                    editor.error = Some("The speech connection changed. Verify the current fields.".into());
                    cx.notify();
                    return;
                }
                let Some(desktop) = this.desktop.as_mut().filter(|desktop| idle(desktop)) else {
                    return;
                };
                let candidate = match result {
                    Ok(Ok(candidate)) => candidate,
                    Ok(Err(error)) => {
                        editor.error = Some(error.to_string());
                        cx.notify();
                        return;
                    }
                    Err(_) => {
                        editor.error = Some("Speech connection verification was interrupted.".into());
                        cx.notify();
                        return;
                    }
                };
                if check == SpeechCheck::AzureCredentials {
                    let (settings, key) = candidate;
                    match (chunked_speech_details(&settings), key) {
                        (Ok(details), Some(key)) => {
                            editor.chunked_review = Some(ChunkedTestReview {
                                details,
                                azure_key_needed: false,
                                probe: SpeechProbe {
                                    settings,
                                    credential: ProbeCredential::Entered(key),
                                    speech_language: checked_language,
                                    previous,
                                },
                            });
                        }
                        (Err(error), _) => editor.error = Some(error.to_string()),
                        (_, None) => editor.error = Some(freely_stt::CloudSpeechError::Authentication.to_string()),
                    }
                    cx.notify();
                    return;
                }
                match publish_speech_selection(
                    &desktop.settings_store,
                    &mut desktop.settings,
                    previous.as_ref(),
                    verified_language.as_deref(),
                    Some(candidate),
                    cloud_speech_credential_store,
                ) {
                    Ok(cleanup_error) => {
                        desktop.error = cleanup_error.map(|_| {
                            "The saved speech connection changed. The previous key could not be removed.".into()
                        });
                        this.close_speech_setup(cx);
                    }
                    Err(error) => editor.error = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn use_local_speech(&mut self, cx: &mut Context<Self>) {
        let Some(desktop) = self.desktop.as_mut().filter(|desktop| idle(desktop)) else {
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

enum ProbeCredential {
    Entered(Zeroizing<String>),
    Saved(CloudSpeechSettings),
    NoAuth,
}

fn takes_credential(settings: &CloudSpeechSettings) -> bool {
    settings
        .compatible_endpoint
        .as_ref()
        .is_none_or(|endpoint| endpoint.authentication == CompatibleSpeechAuthentication::ApiKey)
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

fn same_scope(left: &CloudSpeechSettings, right: &CloudSpeechSettings) -> bool {
    left.provider == right.provider
        && left.credential_id == right.credential_id
        && (!CloudSpeechProvider::REGIONAL_PROVIDERS.contains(&left.provider)
            || (left.region == right.region && left.google_project == right.google_project))
        && left
            .compatible_endpoint
            .as_ref()
            .map(CompatibleSpeechEndpoint::url)
            == right
                .compatible_endpoint
                .as_ref()
                .map(CompatibleSpeechEndpoint::url)
}

fn publish_speech_selection(
    store: &DesktopSettingsStore,
    current: &mut DesktopSettings,
    previous: Option<&CloudSpeechSettings>,
    verified_language: Option<&str>,
    candidate: Option<(CloudSpeechSettings, Option<Zeroizing<String>>)>,
    vault: impl Fn(&CloudSpeechSettings) -> Arc<dyn CredentialStoring>,
) -> anyhow::Result<Option<CredentialStoreError>> {
    let mut writer = store.open_writer()?;
    let mut next = store.read_existing()?;
    if next.cloud_speech.as_ref() != previous
        || verified_language
            .is_some_and(|expected| expected != next.preferences.audio.speech_language)
    {
        *current = next;
        anyhow::bail!("The saved speech settings changed. Verify the selected connection again.");
    }
    let previous = next.cloud_speech.take();
    let candidate_vault = if let Some((settings, key)) = candidate {
        anyhow::ensure!(
            settings.valid() && takes_credential(&settings) == key.is_some(),
            "Verify the exact speech connection and its authentication before saving."
        );
        anyhow::ensure!(
            !previous
                .as_ref()
                .is_some_and(|saved| same_scope(saved, &settings)),
            "A replacement speech connection needs a new credential scope."
        );
        let stored = if let Some(key) = key {
            let stored = vault(&settings);
            if let Err(error) = stored.save(&key) {
                // The AWS vault rolls back its own staging and preserves a committed record.
                if settings.provider != CloudSpeechProvider::AwsTranscribe {
                    let _ = stored.delete();
                }
                return Err(error.into());
            }
            Some(stored)
        } else {
            None
        };
        next.cloud_speech = Some(settings);
        stored
    } else {
        None
    };

    let published = writer.save(&next);
    let committed = store.read_existing()?;
    let matches_selection = committed.cloud_speech == next.cloud_speech;
    if !matches_selection {
        if let Some(candidate) = candidate_vault {
            let still_referenced = committed
                .cloud_speech
                .as_ref()
                .zip(next.cloud_speech.as_ref())
                .is_some_and(|(current, next)| same_scope(current, next));
            if !still_referenced {
                let _ = candidate.delete();
            }
        }
    }
    *current = committed;
    published?;
    anyhow::ensure!(
        matches_selection,
        "The speech selection could not be confirmed on disk."
    );
    Ok(previous
        .filter(takes_credential)
        .filter(|previous| {
            !current
                .cloud_speech
                .as_ref()
                .is_some_and(|selected| same_scope(selected, previous))
        })
        .and_then(|previous| vault(&previous).delete().err()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_llm::InMemoryCredentialStore;
    use std::{cell::Cell, path::PathBuf};

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new(scope: &CloudSpeechSettings) -> Self {
            let directory =
                std::env::temp_dir().join(format!("freely-cloud-speech-{}", scope.credential_id));
            std::fs::create_dir(&directory).unwrap();
            Self(directory)
        }

        fn store(&self) -> DesktopSettingsStore {
            DesktopSettingsStore::new(&self.0)
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn deepgram() -> CloudSpeechSettings {
        CloudSpeechSettings::new(
            CloudSpeechProvider::Deepgram,
            CloudSpeechRegion::EuropeanUnion,
            "nova-3".into(),
        )
    }

    fn compatible(
        endpoint: &str,
        authentication: CompatibleSpeechAuthentication,
    ) -> CloudSpeechSettings {
        CloudSpeechSettings::new_openai_compatible(
            CompatibleSpeechEndpoint::new(endpoint, authentication).unwrap(),
            "Exact-Model".into(),
        )
    }

    #[test]
    fn chunked_consent_expires_for_a_different_full_endpoint_or_authentication() {
        let settings = compatible(
            "https://speech.invalid/Team/audio/transcriptions",
            CompatibleSpeechAuthentication::ApiKey,
        );
        let mut selected = DesktopSettings::default();
        selected.cloud_speech = Some(settings.clone());
        let consent = SpeechConsent {
            settings: settings.clone(),
            audio: selected.preferences.audio.clone(),
        };
        assert!(consent.matches(&selected));
        let changed = selected.cloud_speech.as_mut().unwrap();
        changed.compatible_endpoint = Some(
            CompatibleSpeechEndpoint::new(
                "https://speech.invalid/OtherTeam/audio/transcriptions",
                CompatibleSpeechAuthentication::ApiKey,
            )
            .unwrap(),
        );
        assert!(!same_scope(changed, &settings));
        assert!(!consent.matches(&selected));

        let mut changed = settings;
        changed.compatible_endpoint.as_mut().unwrap().authentication =
            CompatibleSpeechAuthentication::NoAuth;
        selected.cloud_speech = Some(changed);
        assert!(!consent.matches(&selected));
    }

    #[test]
    fn no_auth_route_saves_and_disconnects_without_accessing_the_vault() {
        let settings = compatible(
            "https://speech.invalid/Team/audio/transcriptions",
            CompatibleSpeechAuthentication::NoAuth,
        );
        let directory = TestDirectory::new(&settings);
        let store = directory.store();
        let mut current = DesktopSettings::default();
        let unreachable_vault = |_: &CloudSpeechSettings| -> Arc<dyn CredentialStoring> {
            panic!("An unauthenticated route must not access the credential vault")
        };
        assert!(publish_speech_selection(
            &store,
            &mut current,
            None,
            None,
            Some((settings.clone(), None)),
            unreachable_vault,
        )
        .unwrap()
        .is_none());
        assert_eq!(
            store.read_existing().unwrap().cloud_speech,
            Some(settings.clone())
        );
        assert!(publish_speech_selection(
            &store,
            &mut current,
            Some(&settings),
            None,
            None,
            unreachable_vault,
        )
        .unwrap()
        .is_none());
        assert!(store.read_existing().unwrap().cloud_speech.is_none());
    }

    #[test]
    fn consent_reserves_the_selected_vault_scope_and_exact_audio_preferences() {
        let mut selected = DesktopSettings::default();
        selected.cloud_speech = Some(deepgram());
        let consent = SpeechConsent {
            settings: selected.cloud_speech.clone().unwrap(),
            audio: selected.preferences.audio.clone(),
        };
        assert!(consent.matches(&selected));

        selected.preferences.audio.microphone_device_uid = Some("aDifferentMic".into());
        assert!(!consent.matches(&selected));
        selected.preferences.audio = consent.audio.clone();
        selected.cloud_speech = Some(deepgram());
        assert!(!consent.matches(&selected));
        selected.cloud_speech = Some(consent.settings.clone());
        selected.cloud_speech.as_mut().unwrap().region = CloudSpeechRegion::Global;
        assert!(!consent.matches(&selected));
    }

    #[test]
    fn aws_consent_expires_if_exact_locale_or_region_changes() {
        use freely_storage::{AwsTranscribeRegion, AWS_TRANSCRIBE_STANDARD_MODEL};
        let mut selected = DesktopSettings::default();
        let settings = CloudSpeechSettings::new_aws(
            AwsTranscribeRegion::EuropeCentral1,
            "de-DE".into(),
            AWS_TRANSCRIBE_STANDARD_MODEL.into(),
        );
        selected.cloud_speech = Some(settings.clone());
        let consent = SpeechConsent {
            settings,
            audio: selected.preferences.audio.clone(),
        };
        assert!(consent.matches(&selected));

        let settings = selected.cloud_speech.as_mut().unwrap();
        settings.aws_language_code = Some("en-US".into());
        assert!(!consent.matches(&selected));

        let settings = selected.cloud_speech.as_mut().unwrap();
        settings.aws_language_code = Some("de-DE".into());
        settings.region = CloudSpeechRegion::AwsTranscribe(AwsTranscribeRegion::EuropeWest1);
        assert!(!consent.matches(&selected));
    }

    #[test]
    fn changing_the_google_project_invalidates_consent_and_the_vault_scope() {
        use freely_storage::GoogleCloudSpeechRegion;

        let settings = CloudSpeechSettings::new_google(
            GoogleCloudSpeechRegion::Eu,
            "original-project".into(),
            "en-US".into(),
            "long".into(),
        );
        let mut selected = DesktopSettings::default();
        selected.cloud_speech = Some(settings.clone());
        let consent = SpeechConsent {
            settings: settings.clone(),
            audio: selected.preferences.audio.clone(),
        };
        assert!(consent.matches(&selected));

        selected.cloud_speech.as_mut().unwrap().locale = Some("fr-FR".into());
        assert!(!consent.matches(&selected));
        assert!(same_scope(
            &settings,
            selected.cloud_speech.as_ref().unwrap()
        ));

        selected.cloud_speech.as_mut().unwrap().google_project = Some("another-project".into());
        assert!(!consent.matches(&selected));
        assert!(!same_scope(
            &settings,
            selected.cloud_speech.as_ref().unwrap()
        ));
    }

    #[test]
    fn verified_cloud_replacement_retires_the_old_key_after_disk_readback() {
        let previous = deepgram();
        let next = deepgram();
        let directory = TestDirectory::new(&previous);
        let store = directory.store();
        let mut current = DesktopSettings::default();
        current.cloud_speech = Some(previous.clone());
        current.preferences.audio.speech_language = "ru".into();
        store.open_writer().unwrap().save(&current).unwrap();

        let old_vault = Arc::new(InMemoryCredentialStore::default());
        old_vault.save("fixture-previous-key").unwrap();
        let new_vault = Arc::new(InMemoryCredentialStore::default());
        let pending = Zeroizing::new("fixture-verified-key".into());
        let read_before_retirement = Cell::new(false);
        let retired = publish_speech_selection(
            &store,
            &mut current,
            Some(&previous),
            Some("ru"),
            Some((next.clone(), Some(pending))),
            |scope| {
                if scope == &previous {
                    assert_eq!(
                        store.read_existing().unwrap().cloud_speech,
                        Some(next.clone())
                    );
                    read_before_retirement.set(true);
                    old_vault.clone()
                } else {
                    assert_eq!(scope, &next);
                    new_vault.clone()
                }
            },
        )
        .unwrap();
        assert!(retired.is_none());
        assert!(read_before_retirement.get());
        assert_eq!(current.cloud_speech, Some(next));
        assert!(old_vault.load().unwrap().is_none());
        assert_eq!(
            new_vault.load().unwrap().as_deref(),
            Some("fixture-verified-key")
        );
    }

    #[test]
    fn a_verified_probe_cannot_publish_after_the_saved_language_changes() {
        let previous = deepgram();
        let directory = TestDirectory::new(&previous);
        let store = directory.store();
        let mut current = DesktopSettings::default();
        current.cloud_speech = Some(previous.clone());
        current.preferences.audio.speech_language = "ru".into();
        store.open_writer().unwrap().save(&current).unwrap();

        let pending = Zeroizing::new("fixture-candidate-key".into());
        assert!(publish_speech_selection(
            &store,
            &mut current,
            Some(&previous),
            Some("en"),
            Some((deepgram(), Some(pending))),
            |_| panic!("stale verification must not write a key"),
        )
        .is_err());
        assert_eq!(store.read_existing().unwrap().cloud_speech, Some(previous));
    }
}
