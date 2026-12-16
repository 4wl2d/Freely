//! Build a probe from the current editor values. Any key belongs only to
//! this endpoint, project and provider. The probe can be reviewed before it runs.
use super::{exact_locale, publication::publish_speech_selection, SpeechCheck, SpeechSetup};
use crate::windows_app::SetupWindow;
use freely_desktop::cloud_speech::{
    can_reuse_credential, cloud_speech_credential_store, normalize_aws_transcribe_credential,
    verify_azure_fast_credentials_with_key, verify_chunked_connection_with_synthetic_audio,
    verify_connection_with_credential,
};
use freely_llm::{validate_credential, CredentialStoreError};
use freely_storage::{
    valid_aws_transcribe_language, CloudSpeechProvider, CloudSpeechRegion, CloudSpeechSettings,
    CompatibleSpeechEndpoint, DesktopSettings, DesktopSettingsStore, InterfaceLanguage,
};
use freely_stt::CloudSpeechError;
use gpui::Context;
use zeroize::Zeroizing;

enum ProbeCredential {
    Entered(Zeroizing<String>),
    Saved(CloudSpeechSettings),
    NoAuth,
}

pub(super) struct SpeechProbe {
    pub(super) settings: CloudSpeechSettings,
    credential: ProbeCredential,
    pub(super) speech_language: String,
    previous: Option<CloudSpeechSettings>,
    rechecking_saved: bool,
}

impl SpeechProbe {
    pub(super) fn fields_match(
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

    pub(super) fn from_editor(
        editor: &mut SpeechSetup,
        saved: &DesktopSettings,
        cx: &mut Context<SetupWindow>,
    ) -> Result<Self, String> {
        let settings = read_settings(editor, saved.interface_language, cx)?;
        let key = editor
            .key
            .update(cx, |field, cx| field.take_secret(cx))
            .map(Zeroizing::new);
        let credential = read_credential(key, saved, &settings, &mut editor.allow_saved_key)?;
        let rechecking_saved = saved.cloud_speech.as_ref().is_some_and(|previous| {
            freely_desktop::cloud_speech::rechecks_saved_route(
                previous,
                &settings,
                matches!(credential, ProbeCredential::Entered(_)),
            )
        });
        Ok(Self {
            settings,
            credential,
            speech_language: saved.preferences.audio.speech_language.clone(),
            previous: saved.cloud_speech.clone(),
            rechecking_saved,
        })
    }

    pub(super) fn checked_saved_route(&self) -> Option<&CloudSpeechSettings> {
        self.previous.as_ref().filter(|_| self.rechecking_saved)
    }

    fn verified_language(&self) -> Option<&str> {
        exact_locale(&self.settings)
            .is_none()
            .then_some(&self.speech_language)
    }

    pub(super) fn check_committed_scope(&self, store: &DesktopSettingsStore) -> anyhow::Result<()> {
        let current = store.read_existing()?;
        let same_language = self
            .verified_language()
            .is_none_or(|language| current.preferences.audio.speech_language == language);
        anyhow::ensure!(
            current.cloud_speech == self.previous && same_language,
            "The saved speech settings changed. Reopen the speech settings before sending a test."
        );
        Ok(())
    }

    pub(super) fn publish(
        self,
        store: &DesktopSettingsStore,
        current: &mut DesktopSettings,
    ) -> anyhow::Result<Option<CredentialStoreError>> {
        let language = self.verified_language().map(str::to_owned);
        let key = match self.credential {
            ProbeCredential::Entered(key) => Some(key),
            ProbeCredential::NoAuth => None,
            ProbeCredential::Saved(_) => return Err(CloudSpeechError::Authentication.into()),
        };
        publish_speech_selection(
            store,
            current,
            self.previous.as_ref(),
            language.as_deref(),
            Some((self.settings, key)),
            cloud_speech_credential_store,
        )
    }

    pub(super) async fn verify(self, check: SpeechCheck) -> Result<Self, CloudSpeechError> {
        let Self {
            settings,
            credential,
            speech_language,
            previous,
            rechecking_saved,
        } = self;
        let key = match credential {
            ProbeCredential::Entered(key) => Some(key),
            ProbeCredential::Saved(saved) => Some(
                cloud_speech_credential_store(&saved)
                    .load()
                    .map_err(|_| CloudSpeechError::Authentication)?
                    .map(Zeroizing::new)
                    .ok_or(CloudSpeechError::Authentication)?,
            ),
            ProbeCredential::NoAuth => None,
        };
        let credential = key.as_deref().map(String::as_str);
        if check == SpeechCheck::AzureCredentials {
            verify_azure_fast_credentials_with_key(
                &settings,
                credential.ok_or(CloudSpeechError::Authentication)?,
            )
            .await?;
        } else if settings.provider.is_chunked() {
            verify_chunked_connection_with_synthetic_audio(&settings, &speech_language, credential)
                .await?;
        } else {
            verify_connection_with_credential(
                &settings,
                &speech_language,
                credential.ok_or(CloudSpeechError::Authentication)?,
            )
            .await?;
        }
        Ok(Self {
            settings,
            credential: key.map_or(ProbeCredential::NoAuth, ProbeCredential::Entered),
            speech_language,
            previous,
            rechecking_saved,
        })
    }
}

fn read_settings(
    editor: &mut SpeechSetup,
    language: InterfaceLanguage,
    cx: &mut Context<SetupWindow>,
) -> Result<CloudSpeechSettings, String> {
    let localize = |english: &str, russian: &str| match language {
        InterfaceLanguage::English => english.to_owned(),
        InterfaceLanguage::Russian => russian.to_owned(),
    };
    let model = editor.model.read(cx).value().to_owned();
    if model.is_empty()
        || model.len() > 256
        || model.trim() != model
        || model.chars().any(char::is_control)
    {
        return Err(localize(
            "Enter an exact transcription model ID.",
            "Введите точный идентификатор модели распознавания.",
        ));
    }
    let invalid = || {
        localize(
            "Check the exact model ID, speech locale, region, and project when required.",
            "Проверьте точный идентификатор модели, код языка, регион и, если требуется, проект.",
        )
    };
    let settings = if editor.provider == CloudSpeechProvider::AwsTranscribe {
        let CloudSpeechRegion::AwsTranscribe(region) = editor.region else {
            return Err(invalid());
        };
        let language = editor.speech_locale.read(cx).value();
        if !valid_aws_transcribe_language(language) {
            return Err(localize(
                "Enter an AWS speech language code, such as en-US.",
                "Введите код языка речи AWS, например ru-RU.",
            ));
        }
        CloudSpeechSettings::new_aws(region, language.into(), model)
    } else if CloudSpeechProvider::REGIONAL_PROVIDERS.contains(&editor.provider) {
        let locale = editor.speech_locale.read(cx).value().to_owned();
        match editor.region {
            CloudSpeechRegion::GoogleCloudSpeech(region) => {
                let project = editor.google_project.read(cx).value();
                if editor.observed_google_project != project {
                    editor.observed_google_project = project.to_owned();
                    editor.key.update(cx, |key, cx| key.set(String::new(), cx));
                    return Err(localize(
                        "The Google project changed. Re-enter its OAuth access token.",
                        "Проект Google изменился. Заново введите токен доступа OAuth для этого проекта.",
                    ));
                }
                CloudSpeechSettings::new_google(region, project.into(), locale, model)
            }
            CloudSpeechRegion::AzureSpeech(region) => {
                CloudSpeechSettings::new_azure_fast(region, locale)
            }
            CloudSpeechRegion::YandexSpeechKit(region) => {
                CloudSpeechSettings::new_yandex(region, locale, model)
            }
            _ => return Err(invalid()),
        }
    } else if editor.provider == CloudSpeechProvider::OpenAiCompatibleTranscription {
        let authentication = editor.authentication.ok_or_else(invalid)?;
        let endpoint = editor.endpoint.read(cx).value();
        if editor.observed_endpoint != endpoint {
            editor.observed_endpoint = endpoint.to_owned();
            editor.key.update(cx, |key, cx| key.set(String::new(), cx));
            return Err(localize(
                "The endpoint changed. Re-enter its API key if required.",
                "Адрес изменился. Заново введите ключ API, если он нужен.",
            ));
        }
        let endpoint = CompatibleSpeechEndpoint::new(endpoint, authentication).ok_or_else(|| {
            localize(
                "Enter the full HTTPS transcription URL, or an HTTP loopback address, ending in /audio/transcriptions.",
                "Введите полный HTTPS-адрес распознавания или HTTP-адрес loopback с окончанием /audio/transcriptions.",
            )
        })?;
        CloudSpeechSettings::new_openai_compatible(endpoint, model)
    } else {
        CloudSpeechSettings::new(editor.provider, editor.region, model)
    };
    if !settings.valid() || settings.provider != editor.provider {
        return Err(invalid());
    }
    Ok(settings)
}

fn read_credential(
    key: Option<Zeroizing<String>>,
    saved: &DesktopSettings,
    settings: &CloudSpeechSettings,
    allow_saved_key: &mut bool,
) -> Result<ProbeCredential, String> {
    if !settings.requires_credential() {
        return Ok(ProbeCredential::NoAuth);
    }
    let localize = |english: &str, russian: &str| match saved.interface_language {
        InterfaceLanguage::English => english.to_owned(),
        InterfaceLanguage::Russian => russian.to_owned(),
    };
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
    if let Some(key) = key {
        // take_secret emptied the field. The replacement belongs to this
        // attempt only, even if validation, review or the request fails.
        *allow_saved_key = false;
        let value = if settings.provider == CloudSpeechProvider::AwsTranscribe {
            normalize_aws_transcribe_credential(&key).map_err(|_| problem())?
        } else {
            let value = validate_credential(&key).map_err(|error| error.to_string())?;
            Zeroizing::new(value.to_owned())
        };
        return Ok(ProbeCredential::Entered(value));
    }
    saved
        .cloud_speech
        .as_ref()
        .filter(|previous| *allow_saved_key && can_reuse_credential(previous, settings))
        .cloned()
        .map(ProbeCredential::Saved)
        .ok_or_else(problem)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows_app::speech_setup::{ChunkedTestReview, Verification};
    use freely_desktop::cloud_speech::chunked_speech_details;
    use freely_storage::AzureSpeechRegion;

    #[test]
    fn a_consumed_replacement_cannot_fall_back_to_the_saved_credential() {
        let mut saved = DesktopSettings::default();
        let settings = CloudSpeechSettings::new(
            CloudSpeechProvider::Deepgram,
            CloudSpeechRegion::EuropeanUnion,
            "nova-3".into(),
        );
        saved.cloud_speech = Some(settings.clone());
        let mut allow_saved = true;
        assert!(matches!(
            read_credential(None, &saved, &settings, &mut allow_saved),
            Ok(ProbeCredential::Saved(_))
        ));
        for replacement in ["first-replacement", "second-replacement"] {
            // The failed request drops the one-shot key and leaves an empty editor.
            let key = Some(Zeroizing::new(replacement.to_owned()));
            assert!(matches!(
                read_credential(key, &saved, &settings, &mut allow_saved),
                Ok(ProbeCredential::Entered(_))
            ));
            assert!(read_credential(None, &saved, &settings, &mut allow_saved).is_err());
        }
        allow_saved = true; // The user explicitly selects the saved credential.
        assert!(matches!(
            read_credential(None, &saved, &settings, &mut allow_saved),
            Ok(ProbeCredential::Saved(_))
        ));
        let invalid = Some(Zeroizing::new("bad\ncredential".to_owned()));
        assert!(read_credential(invalid, &saved, &settings, &mut allow_saved).is_err());
        assert!(read_credential(None, &saved, &settings, &mut allow_saved).is_err());
    }

    fn azure_probe() -> SpeechProbe {
        SpeechProbe {
            settings: CloudSpeechSettings::new_azure_fast(
                AzureSpeechRegion::EastUs2,
                "en-US".into(),
            ),
            credential: ProbeCredential::Entered(Zeroizing::new("test-key".into())),
            speech_language: "en-US".into(),
            previous: None,
            rechecking_saved: false,
        }
    }

    #[tokio::test]
    async fn a_rejected_replacement_does_not_retry_with_the_saved_key() {
        use freely_storage::CompatibleSpeechAuthentication;
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
        use tokio::net::TcpListener;
        use tokio::time::{timeout, Duration};

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = CompatibleSpeechEndpoint::new(
            &format!(
                "http://{}/v1/audio/transcriptions",
                listener.local_addr().unwrap()
            ),
            CompatibleSpeechAuthentication::ApiKey,
        )
        .unwrap();
        let route =
            || CloudSpeechSettings::new_openai_compatible(endpoint.clone(), "fixture".into());
        let mut saved = DesktopSettings::default();
        saved.cloud_speech = Some(route());
        let mut allow_saved = true;
        let replacement = Some(Zeroizing::new("test-replacement".to_owned()));
        let credential = read_credential(replacement, &saved, &route(), &mut allow_saved).unwrap();
        let probe = SpeechProbe {
            settings: route(),
            credential,
            speech_language: "en".into(),
            previous: saved.cloud_speech.clone(),
            rechecking_saved: false,
        };
        let reject = async {
            let (socket, _) = listener.accept().await.unwrap();
            let mut request = BufReader::new(socket);
            let mut authorized = false;
            let mut length = 0;
            loop {
                let mut header = String::new();
                assert!(request.read_line(&mut header).await.unwrap() > 0);
                if header == "\r\n" {
                    break;
                }
                let header = header.trim_end().to_ascii_lowercase();
                authorized |= header == "authorization: bearer test-replacement";
                if let Some(value) = header.strip_prefix("content-length: ") {
                    length = value.parse::<usize>().unwrap();
                }
            }
            assert!(authorized && (44..=512 * 1024).contains(&length));
            request.read_exact(&mut vec![0; length]).await.unwrap();
            let response =
                b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            request.get_mut().write_all(response).await.unwrap();
        };
        let (result, ()) = timeout(Duration::from_secs(10), async {
            tokio::join!(probe.verify(SpeechCheck::Connection), reject)
        })
        .await
        .unwrap();
        assert!(matches!(result, Err(CloudSpeechError::Authentication)));
        assert!(read_credential(None, &saved, &route(), &mut allow_saved).is_err());
    }

    #[test]
    fn cancel_at_either_azure_review_requires_the_replacement_again() {
        let mut saved = DesktopSettings::default();
        saved.cloud_speech = Some(azure_probe().settings);
        for check in [SpeechCheck::AzureCredentials, SpeechCheck::Connection] {
            let mut probe = azure_probe();
            let mut allow_saved = true;
            probe.credential = read_credential(
                Some(Zeroizing::new("new-key".to_owned())),
                &saved,
                &probe.settings,
                &mut allow_saved,
            )
            .unwrap();
            let settings = probe.settings.clone();
            let details = chunked_speech_details(&settings).unwrap();
            let mut state = Verification::Review(Box::new(ChunkedTestReview {
                details,
                check,
                probe,
            }));
            state.cancel_review();
            assert!(matches!(state, Verification::Editing));
            assert!(read_credential(None, &saved, &settings, &mut allow_saved).is_err());
        }
    }

    #[test]
    fn reviewing_a_key_check_cannot_send_audio_and_an_audio_confirmation_is_single_use() {
        let probe = azure_probe();
        let details = chunked_speech_details(&probe.settings).unwrap();
        let mut state = Verification::Review(Box::new(ChunkedTestReview {
            details,
            probe,
            check: SpeechCheck::AzureCredentials,
        }));
        assert!(state.take_review(SpeechCheck::Connection).is_none());
        let probe = state.take_review(SpeechCheck::AzureCredentials).unwrap();
        assert!(state.take_review(SpeechCheck::AzureCredentials).is_none());
        let details = chunked_speech_details(&probe.settings).unwrap();
        state = Verification::Review(Box::new(ChunkedTestReview {
            details,
            probe,
            check: SpeechCheck::Connection,
        }));
        assert!(state.take_review(SpeechCheck::AzureCredentials).is_none());
        assert!(state.take_review(SpeechCheck::Connection).is_some());
        assert!(state.take_review(SpeechCheck::Connection).is_none());
    }

    #[test]
    fn a_replaced_cloud_route_invalidates_a_reviewed_test_before_transmission() {
        let probe = azure_probe();
        let directory = tempfile::tempdir().unwrap();
        let store = DesktopSettingsStore::new(directory.path());
        assert!(probe.check_committed_scope(&store).is_ok());
        let mut selected = DesktopSettings::default();
        selected.cloud_speech = Some(azure_probe().settings);
        store.open_writer().unwrap().save(&selected).unwrap();
        assert!(probe.check_committed_scope(&store).is_err());
    }

    #[test]
    fn saved_streaming_keys_are_rechecked_only_against_the_current_selection() {
        let directory = tempfile::tempdir().unwrap();
        let store = DesktopSettingsStore::new(directory.path());
        let mut selected = DesktopSettings::default();
        let deepgram = || {
            CloudSpeechSettings::new(
                CloudSpeechProvider::Deepgram,
                CloudSpeechRegion::EuropeanUnion,
                "nova-3".into(),
            )
        };
        let previous = deepgram();
        selected.cloud_speech = Some(previous.clone());
        store.open_writer().unwrap().save(&selected).unwrap();
        let probe = SpeechProbe {
            settings: deepgram(),
            credential: ProbeCredential::Saved(previous.clone()),
            speech_language: selected.preferences.audio.speech_language.clone(),
            previous: Some(previous),
            rechecking_saved: true,
        };
        assert!(probe.check_committed_scope(&store).is_ok());
        selected.cloud_speech = Some(deepgram());
        store.open_writer().unwrap().save(&selected).unwrap();
        assert!(probe.check_committed_scope(&store).is_err());
    }
}
