//! Cloud transcription failures in the user's language. A session and a
//! connection check report them as the English text of [`CloudSpeechError`],
//! so the panels look the words up here instead of showing them raw.
use freely_audio::pipeline::{LOCAL_DECODER_FAILED, STREAMING_FAILED};
use freely_stt::CloudSpeechError;

/// English and Russian copy with the next step. The English is the error's
/// own text, so a report quotes what the user saw.
pub fn failure_copy(error: CloudSpeechError) -> (&'static str, &'static str) {
    match error {
        CloudSpeechError::Configuration => (
            "The cloud transcription settings are not valid. Check the region, model and language.",
            "Настройки облачной расшифровки заполнены неверно. Проверьте регион, модель и язык.",
        ),
        CloudSpeechError::Authentication => (
            "The cloud transcription service refused the credentials. Check them in the cloud transcription settings.",
            "Сервис облачной расшифровки отклонил данные для входа. Проверьте их в настройках облачной расшифровки.",
        ),
        CloudSpeechError::RateLimited => (
            "The cloud transcription service limited this connection. Wait a moment, then try again.",
            "Сервис облачной расшифровки ограничил подключение. Подождите немного и повторите попытку.",
        ),
        CloudSpeechError::Rejected => (
            "The cloud transcription service rejected the request. Check the model, language and account.",
            "Сервис облачной расшифровки отклонил запрос. Проверьте модель, язык и аккаунт.",
        ),
        CloudSpeechError::RedirectDenied => (
            "The cloud transcription service redirected the connection. Check the server address.",
            "Сервис облачной расшифровки перенаправил подключение на другой адрес. Проверьте адрес сервера.",
        ),
        CloudSpeechError::Unavailable => (
            "The cloud transcription service is unavailable. Wait a moment, then try again.",
            "Сервис облачной расшифровки недоступен. Подождите немного и повторите попытку.",
        ),
        CloudSpeechError::TimedOut => (
            "The cloud transcription service did not answer in time. Check your internet connection, then try again.",
            "Сервис облачной расшифровки не ответил вовремя. Проверьте подключение к интернету и повторите попытку.",
        ),
        CloudSpeechError::Disconnected => (
            "The connection to the cloud transcription service closed. Check your internet connection, then try again.",
            "Связь с сервисом облачной расшифровки прервалась. Проверьте подключение к интернету и повторите попытку.",
        ),
        CloudSpeechError::InvalidAudio => (
            "The cloud transcription service could not read the audio. Try again.",
            "Сервис облачной расшифровки не смог прочитать звук. Повторите попытку.",
        ),
        CloudSpeechError::Protocol => (
            "The cloud transcription service sent an unexpected response. Try again.",
            "Сервис облачной расшифровки прислал неожиданный ответ. Повторите попытку.",
        ),
    }
}

/// The copy for an error text a session or a check reported, when it is a
/// cloud transcription failure.
pub fn reported_failure(raw: &str) -> Option<(&'static str, &'static str)> {
    if raw == STREAMING_FAILED {
        return Some(failure_copy(CloudSpeechError::Disconnected));
    }
    CloudSpeechError::from_message(raw).map(failure_copy)
}

/// The copy for a failed transcription on this computer. The sound still
/// arrives, and trying again loads the speech model again.
pub fn local_failure(raw: &str) -> Option<(&'static str, &'static str)> {
    (raw == LOCAL_DECODER_FAILED).then_some((
        "Transcription on this computer stopped. Try again to start it.",
        "Расшифровка на этом компьютере остановилась. Нажмите «Повторить», чтобы запустить её снова.",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_cloud_failure_has_both_languages_and_the_glossary_words() {
        for error in CloudSpeechError::ALL {
            let (english, russian) = failure_copy(error);
            assert_eq!(english, error.to_string());
            assert_eq!(
                reported_failure(&error.to_string()),
                Some((english, russian))
            );
            assert!(english.contains("cloud transcription"), "{english}");
            assert!(russian.contains("облачной расшифровки"), "{russian}");
            // The words name what the user can do now. The panels offer
            // Retry, never "resume this source".
            for stale in ["cloud speech", "Resume", "endpoint"] {
                assert!(!english.contains(stale), "{english}");
            }
        }
        assert_eq!(reported_failure("The device disconnected."), None);
        assert_eq!(
            reported_failure(STREAMING_FAILED),
            Some(failure_copy(CloudSpeechError::Disconnected))
        );
        // A failure on this computer is not one of the cloud service.
        assert_eq!(reported_failure(LOCAL_DECODER_FAILED), None);
        assert!(local_failure(LOCAL_DECODER_FAILED).is_some());
        assert_eq!(local_failure(STREAMING_FAILED), None);
    }
}
