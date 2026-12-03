use super::{
    AzureSpeechRegion, CloudSpeechProvider, CloudSpeechRegion, CloudSpeechSettings,
    GoogleCloudSpeechRegion, YandexSpeechKitRegion,
};

/// The versioned Freely profile for Azure's managed Fast Transcription model.
pub const AZURE_FAST_TRANSCRIPTION_PROFILE_ID: &str = "azure-fast-transcription-2025-10-15";

impl CloudSpeechSettings {
    pub fn new_google(
        region: GoogleCloudSpeechRegion,
        project: String,
        locale: String,
        model: String,
    ) -> Self {
        Self {
            locale: Some(locale),
            google_project: Some(project),
            ..Self::new(
                CloudSpeechProvider::GoogleCloudSpeech,
                CloudSpeechRegion::GoogleCloudSpeech(region),
                model,
            )
        }
    }

    pub fn new_azure_fast(region: AzureSpeechRegion, locale: String) -> Self {
        Self {
            locale: Some(locale),
            ..Self::new(
                CloudSpeechProvider::AzureFast,
                CloudSpeechRegion::AzureSpeech(region),
                AZURE_FAST_TRANSCRIPTION_PROFILE_ID.into(),
            )
        }
    }

    pub fn new_yandex(region: YandexSpeechKitRegion, locale: String, model: String) -> Self {
        Self {
            locale: Some(locale),
            ..Self::new(
                CloudSpeechProvider::YandexSpeechKit,
                CloudSpeechRegion::YandexSpeechKit(region),
                model,
            )
        }
    }

    pub(super) fn valid_regional_fields(&self) -> bool {
        let locale = self.locale.as_deref();
        let project = self.google_project.as_deref();
        match self.provider {
            CloudSpeechProvider::GoogleCloudSpeech => {
                project.is_some_and(valid_google_project)
                    && locale.is_some_and(valid_google_locale)
                    && valid_regional_model(&self.model, false)
            }
            CloudSpeechProvider::AzureFast => {
                project.is_none()
                    && locale.is_some_and(valid_azure_locale)
                    && self.model == AZURE_FAST_TRANSCRIPTION_PROFILE_ID
            }
            CloudSpeechProvider::YandexSpeechKit => {
                project.is_none()
                    && locale.is_some_and(valid_yandex_locale)
                    && valid_regional_model(&self.model, true)
            }
            _ => project.is_none() && locale.is_none(),
        }
    }
}

fn valid_google_project(project: &str) -> bool {
    if (6..=20).contains(&project.len()) && project.bytes().all(|byte| byte.is_ascii_digit()) {
        return true;
    }
    (6..=30).contains(&project.len())
        && project.as_bytes()[0].is_ascii_lowercase()
        && !project.ends_with('-')
        && project
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

fn valid_regional_model(model: &str, allow_colon: bool) -> bool {
    !model.is_empty()
        && model.len() <= 128
        && model.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(byte, b'.' | b'-' | b'_')
                || (allow_colon && byte == b':')
        })
}

fn valid_google_locale(locale: &str) -> bool {
    if locale.len() > 35 {
        return false;
    }
    let mut parts = locale.split('-');
    parts.next().is_some_and(|primary| {
        (2..=8).contains(&primary.len()) && primary.bytes().all(|byte| byte.is_ascii_alphabetic())
    }) && parts.all(|part| {
        (1..=8).contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_alphanumeric())
    })
}

fn valid_azure_locale(locale: &str) -> bool {
    locale
        .split_once('-')
        .is_some_and(|(language, qualifiers)| {
            (2..=3).contains(&language.len())
                && language.bytes().all(|byte| byte.is_ascii_lowercase())
                && locale.len() <= 32
                && qualifiers.split('-').all(|part| {
                    (2..=8).contains(&part.len())
                        && part.bytes().all(|byte| byte.is_ascii_alphanumeric())
                })
        })
}

fn valid_yandex_locale(locale: &str) -> bool {
    locale == "auto"
        || locale.split_once('-').is_some_and(|(language, region)| {
            (2..=3).contains(&language.len())
                && language.bytes().all(|byte| byte.is_ascii_alphabetic())
                && region.len() == 2
                && region.bytes().all(|byte| byte.is_ascii_alphabetic())
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn google(project: &str, locale: &str, model: &str) -> CloudSpeechSettings {
        CloudSpeechSettings::new_google(
            GoogleCloudSpeechRegion::Eu,
            project.into(),
            locale.into(),
            model.into(),
        )
    }

    #[test]
    fn regional_settings_round_trip_exact_routes_and_non_secret_metadata() {
        for (settings, provider, region, locale, project) in [
            (
                google("example-project", "zh-Hant-TW", "chirp_3"),
                "googleCloudSpeech",
                json!({"googleCloudSpeech": "eu"}),
                "zh-Hant-TW",
                json!("example-project"),
            ),
            (
                CloudSpeechSettings::new_azure_fast(AzureSpeechRegion::EastUs2, "en-US".into()),
                "azureFast",
                json!({"azureSpeech": "eastus2"}),
                "en-US",
                json!(null),
            ),
            (
                CloudSpeechSettings::new_yandex(
                    YandexSpeechKitRegion::Kazakhstan,
                    "ru-RU".into(),
                    "general:rc".into(),
                ),
                "yandexSpeechKit",
                json!({"yandexSpeechKit": "kz1"}),
                "ru-RU",
                json!(null),
            ),
        ] {
            let encoded = serde_json::to_value(&settings).unwrap();
            assert_eq!(encoded["provider"], provider);
            assert_eq!(encoded["region"], region);
            assert_eq!(encoded["locale"], locale);
            assert_eq!(encoded["model"], settings.model);
            if project.is_null() {
                assert!(encoded.get("googleProject").is_none());
            } else {
                assert_eq!(encoded["googleProject"], project);
            }
            let restored = serde_json::from_value::<CloudSpeechSettings>(encoded).unwrap();
            assert_eq!(restored, settings);
            assert!(restored.valid());
        }
    }

    #[test]
    fn rejects_unscoped_or_malformed_regional_metadata() {
        assert!(google("123456789012", "en-US", "long").valid());
        for settings in [
            google("Project-Test", "en-US", "long"),
            google("example-project-", "en-US", "long"),
            google("example-project", "en--US", "long"),
            google("example-project", "en-US", "long "),
            google("example-project", "en-US", "model:version"),
            CloudSpeechSettings::new_azure_fast(AzureSpeechRegion::EastUs, "en".into()),
            CloudSpeechSettings::new_yandex(
                YandexSpeechKitRegion::Russia,
                "ru-RUS".into(),
                "general".into(),
            ),
        ] {
            assert!(!settings.valid());
        }

        let mut settings = google("example-project", "en-US", "long");
        let mut with_secret = serde_json::to_value(&settings).unwrap();
        with_secret["accessToken"] = json!("synthetic");
        assert!(serde_json::from_value::<CloudSpeechSettings>(with_secret).is_err());

        settings.region = CloudSpeechRegion::EuropeanUnion;
        assert!(!settings.valid());

        let mut azure =
            CloudSpeechSettings::new_azure_fast(AzureSpeechRegion::EastUs, "ru-RU".into());
        assert!(azure.provider.is_chunked());
        azure.model = "arbitrary-model".into();
        assert!(!azure.valid());

        let mut legacy = CloudSpeechSettings::new(
            CloudSpeechProvider::Deepgram,
            CloudSpeechRegion::Global,
            "nova-3".into(),
        );
        assert!(legacy.valid());
        legacy.locale = Some("en-US".into());
        assert!(!legacy.valid());
    }
}
