//! Build a probe from the current editor values. Any key belongs only to
//! this endpoint, project and provider. The probe can be reviewed before it runs.
use super::{
    exact_locale, publication::publish_speech_selection, Field, Problem, SpeechCheck, SpeechSetup,
    SETTINGS_CHANGED,
};
use crate::windows_app::answer_setup::unused_key::UnusedKey;
use crate::windows_app::SetupWindow;
use freely_desktop::cloud_speech::{
    can_reuse_credential, cloud_speech_credential_store, normalize_aws_transcribe_credential,
    verify_azure_fast_credentials_with_key, verify_chunked_connection_with_synthetic_audio,
    verify_connection_with_credential,
};
use freely_llm::validate_credential;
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
                    editor.authentication == endpoint.authentication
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
    ) -> Result<Self, Problem> {
        let settings = read_settings(editor, saved.interface_language, cx)?;
        // What was just typed replaces the key of an attempt that failed.
        let key = editor
            .key
            .update(cx, |field, cx| field.take_secret(cx))
            .map(Zeroizing::new)
            .or_else(|| editor.entered_key.take());
        let credential = read_credential(key, saved, &settings, &mut editor.allow_saved_key)?;
        if let ProbeCredential::Entered(key) = &credential {
            editor.entered_key = Some(key.clone());
        }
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
            SETTINGS_CHANGED
        );
        Ok(())
    }

    pub(super) fn publish(
        self,
        store: &DesktopSettingsStore,
        current: &mut DesktopSettings,
    ) -> anyhow::Result<Option<UnusedKey>> {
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
) -> Result<CloudSpeechSettings, Problem> {
    let problem = |field: Field, english: &str, russian: &str| Problem {
        field: Some(field),
        words: match language {
            InterfaceLanguage::English => english,
            InterfaceLanguage::Russian => russian,
        }
        .to_owned(),
    };
    let model = editor.model.read(cx).value().to_owned();
    if model.is_empty()
        || model.len() > 256
        || model.trim() != model
        || model.chars().any(char::is_control)
    {
        return Err(problem(
            Field::Model,
            "Enter an exact model ID.",
            "Введите точный ID модели.",
        ));
    }
    let invalid = || match editor.provider {
        CloudSpeechProvider::GoogleCloudSpeech => problem(
            Field::Locale,
            "Check the speech language, the Google Cloud project and the model.",
            "Проверьте язык речи, проект Google Cloud и модель.",
        ),
        CloudSpeechProvider::AzureFast => problem(
            Field::Locale,
            "Enter a speech language Azure supports, such as en-US.",
            "Введите язык речи, который поддерживает Azure, например en-US.",
        ),
        CloudSpeechProvider::YandexSpeechKit => problem(
            Field::Locale,
            "Enter a speech language such as ru-RU, or auto, and the exact model ID.",
            "Введите язык речи, например ru-RU или auto, и точный ID модели.",
        ),
        _ => problem(
            Field::Model,
            "Enter an exact model ID.",
            "Введите точный ID модели.",
        ),
    };
    let settings = if editor.provider == CloudSpeechProvider::AwsTranscribe {
        let CloudSpeechRegion::AwsTranscribe(region) = editor.region else {
            return Err(invalid());
        };
        let language = editor.speech_locale.read(cx).value();
        if !valid_aws_transcribe_language(language) {
            return Err(problem(
                Field::Locale,
                "Enter an AWS speech language code, such as en-US.",
                "Введите код языка речи AWS, например en-US.",
            ));
        }
        CloudSpeechSettings::new_aws(region, language.into(), model)
    } else if CloudSpeechProvider::REGIONAL_PROVIDERS.contains(&editor.provider) {
        let locale = editor.speech_locale.read(cx).value().to_owned();
        match editor.region {
            CloudSpeechRegion::GoogleCloudSpeech(region) => {
                let project = editor.google_project.read(cx).value();
                if editor.observed[Field::Project as usize] != project {
                    editor.text_changed(Field::Project, cx);
                    return Err(problem(
                        Field::Key,
                        "The project changed. Enter its token again.",
                        "Проект изменился. Введите его токен заново.",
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
        let endpoint = editor.endpoint.read(cx).value();
        if editor.observed[Field::Endpoint as usize] != endpoint {
            editor.text_changed(Field::Endpoint, cx);
            return Err(problem(
                Field::Endpoint,
                "The address changed. Enter its API key again if it needs one.",
                "Адрес изменился. Заново введите ключ API, если он нужен.",
            ));
        }
        let endpoint = CompatibleSpeechEndpoint::new(endpoint, editor.authentication).ok_or_else(|| {
            problem(
                Field::Endpoint,
                "Enter the full address, up to /audio/transcriptions. It starts with https://. On this PC, http:// works too.",
                "Введите полный адрес до /audio/transcriptions. Он начинается с https://. На этом компьютере подойдёт и http://.",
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
) -> Result<ProbeCredential, Problem> {
    if !settings.requires_credential() {
        return Ok(ProbeCredential::NoAuth);
    }
    let problem = || {
        let (english, russian) = match settings.provider {
            CloudSpeechProvider::AwsTranscribe => (
                "Enter the access key JSON with accessKeyId and secretAccessKey. Include sessionToken for temporary credentials.",
                "Введите JSON с полями accessKeyId и secretAccessKey. Для временных данных добавьте sessionToken.",
            ),
            CloudSpeechProvider::GoogleCloudSpeech => (
                "Enter a valid Google Cloud OAuth access token for the selected project.",
                "Введите действующий токен OAuth Google Cloud для выбранного проекта.",
            ),
            CloudSpeechProvider::AzureFast => (
                "Enter the Speech resource key for the selected Azure region.",
                "Введите ключ ресурса Speech для выбранного региона Azure.",
            ),
            CloudSpeechProvider::YandexSpeechKit => (
                "Enter the API key of a service account in the selected Yandex Cloud region.",
                "Введите ключ API сервисного аккаунта выбранного региона Yandex Cloud.",
            ),
            _ => ("Enter the service's API key.", "Введите ключ API сервиса."),
        };
        Problem {
            field: Some(Field::Key),
            words: match saved.interface_language {
                InterfaceLanguage::English => english,
                InterfaceLanguage::Russian => russian,
            }
            .to_owned(),
        }
    };
    if let Some(key) = key {
        // take_secret emptied the field. The replacement stays the intent,
        // even if validation, review or the request fails.
        *allow_saved_key = false;
        let value = if settings.provider == CloudSpeechProvider::AwsTranscribe {
            normalize_aws_transcribe_credential(&key).map_err(|_| problem())?
        } else {
            let value = validate_credential(&key).map_err(|_| problem())?;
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
    use crate::windows_app::speech_setup::{ChunkedTestReview, TestFile, Verification};
    use freely_desktop::cloud_speech::chunked_speech_details;
    use freely_storage::AzureSpeechRegion;
    use uuid::Uuid;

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
            // A refused key is dropped and leaves an empty editor.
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

    fn review(probe: SpeechProbe) -> (Uuid, Verification) {
        let id = Uuid::new_v4();
        let test = TestFile {
            id,
            details: chunked_speech_details(&probe.settings).unwrap(),
            settings: probe.settings.clone(),
            language: None,
        };
        let review = Verification::Review(Box::new(ChunkedTestReview { test, probe }));
        (id, review)
    }

    #[test]
    fn leaving_the_test_question_requires_the_replacement_again() {
        let mut saved = DesktopSettings::default();
        let mut probe = azure_probe();
        saved.cloud_speech = Some(probe.settings.clone());
        let mut allow_saved = true;
        probe.credential = read_credential(
            Some(Zeroizing::new("new-key".to_owned())),
            &saved,
            &probe.settings,
            &mut allow_saved,
        )
        .unwrap();
        let settings = probe.settings.clone();
        drop(review(probe));
        assert!(read_credential(None, &saved, &settings, &mut allow_saved).is_err());
    }

    #[test]
    fn a_test_file_is_sent_once_and_only_by_the_page_that_described_it() {
        let (shown, mut state) = review(azure_probe());
        let (other, _) = review(azure_probe());
        assert!(state.take_review(other).is_none());
        assert!(matches!(state, Verification::Review(_)));
        assert!(state.take_review(shown).is_some());
        assert!(matches!(state, Verification::Editing));
        assert!(state.take_review(shown).is_none());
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
