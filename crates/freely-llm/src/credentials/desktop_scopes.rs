use crate::desktop_api_answer::provider_id;
use freely_storage::{ApiAnswerProvider, CloudSpeechProvider};
use uuid::Uuid;

fn connection_id(value: &str) -> bool {
    Uuid::parse_str(value).is_ok_and(|id| !id.is_nil() && id.to_string() == value)
}

fn fingerprint(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

fn answer_namespace(value: &str) -> bool {
    ApiAnswerProvider::ALL
        .into_iter()
        .any(|provider| provider_id(provider) == value)
}

fn speech_provider(namespace: &str) -> Option<CloudSpeechProvider> {
    CloudSpeechProvider::ALL
        .into_iter()
        .chain(CloudSpeechProvider::CHUNKED_PROVIDERS)
        .chain(CloudSpeechProvider::REGIONAL_PROVIDERS)
        .find(|provider| provider.credential_namespace() == namespace)
}

fn speech_account(provider: CloudSpeechProvider, account: &str) -> bool {
    match provider {
        CloudSpeechProvider::GoogleCloudSpeech
        | CloudSpeechProvider::AzureFast
        | CloudSpeechProvider::YandexSpeechKit
        | CloudSpeechProvider::OpenAiCompatibleTranscription => account
            .split_once('/')
            .is_some_and(|(id, recipient)| connection_id(id) && fingerprint(recipient)),
        _ => connection_id(account),
    }
}

#[cfg(any(target_os = "macos", test))]
pub(super) fn is_macos_desktop_item(service: &str, account: &str) -> bool {
    let Some(service) = service.strip_prefix("local.freely.desktop.") else {
        return false;
    };
    if service == "xai-api" {
        return account == "default";
    }
    if service == "chatgpt-plan" {
        return connection_id(account);
    }
    if let Some(answer) = service.strip_prefix("answer.") {
        let valid =
            answer_namespace(answer) || answer.strip_prefix("custom.").is_some_and(fingerprint);
        return valid && connection_id(account);
    }
    service
        .strip_prefix("speech.")
        .and_then(speech_provider)
        .is_some_and(|provider| speech_account(provider, account))
}

#[cfg(any(target_os = "windows", test))]
pub(super) fn is_windows_desktop_target(target: &str) -> bool {
    let Some(target) = target.strip_prefix("Freely/Desktop/") else {
        return false;
    };
    if target == "xai-api/default" {
        return true;
    }
    if let Some(rest) = target.strip_prefix("answer/custom/") {
        return rest
            .split_once('/')
            .is_some_and(|(recipient, id)| fingerprint(recipient) && connection_id(id));
    }
    if let Some(answer) = target.strip_prefix("answer/") {
        return answer
            .split_once('/')
            .is_some_and(|(namespace, id)| answer_namespace(namespace) && connection_id(id));
    }
    let Some((provider, account)) = target
        .strip_prefix("speech/")
        .and_then(|speech| speech.split_once('/'))
        .and_then(|(namespace, account)| Some((speech_provider(namespace)?, account)))
    else {
        return false;
    };
    if provider == CloudSpeechProvider::AwsTranscribe {
        if let Some((id, page)) = account.split_once("/page-") {
            // One Credential Manager blob holds 2,560 bytes. AWS pages are
            // indexed from zero up to the maximum encoded IAM record length.
            const PAGES: usize = super::AWS_TRANSCRIBE_CREDENTIAL_MAX_BYTES.div_ceil(2_560);
            return connection_id(id)
                && page
                    .parse::<usize>()
                    .is_ok_and(|index| index < PAGES && index.to_string() == page);
        }
    }
    speech_account(provider, account)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "12345678-1234-4321-8765-123456789012";
    const HASH: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    #[test]
    fn mac_accepts_named_desktop_services_and_preserves_legacy_or_unrecognized_items() {
        for (service, account) in [
            ("local.freely.desktop.xai-api".into(), "default".into()),
            ("local.freely.desktop.chatgpt-plan".into(), ID.into()),
            ("local.freely.desktop.answer.openrouter".into(), ID.into()),
            (
                format!("local.freely.desktop.answer.custom.{HASH}"),
                ID.into(),
            ),
            (
                "local.freely.desktop.speech.aws-transcribe".into(),
                ID.into(),
            ),
            (
                "local.freely.desktop.speech.yandex-speechkit".into(),
                format!("{ID}/{HASH}"),
            ),
        ] {
            assert!(is_macos_desktop_item(&service, &account), "{service}");
        }
        for (service, account) in [
            ("com.freely.xai-api", "default"),
            ("com.meetingcopilot.xai-api", "default"),
            ("local.freely.subscription", "oauth-tokens"),
            ("local.freely.desktop.answer.other", ID),
            ("local.freely.desktop.speech.azure-fast", ID),
            ("local.freely.desktop.chatgpt-plan", "personal"),
        ] {
            assert!(!is_macos_desktop_item(service, account), "{service}");
        }
    }

    #[test]
    fn windows_accepts_orphaned_aws_pages_and_preserves_other_native_targets() {
        for target in [
            "Freely/Desktop/xai-api/default".into(),
            format!("Freely/Desktop/answer/custom/{HASH}/{ID}"),
            format!("Freely/Desktop/speech/azure-fast/{ID}/{HASH}"),
            format!("Freely/Desktop/speech/aws-transcribe/{ID}"),
            format!("Freely/Desktop/speech/aws-transcribe/{ID}/page-13"),
        ] {
            assert!(is_windows_desktop_target(&target), "{target}");
        }
        for target in [
            "Freely/xai-api/default".into(),
            "Freely/subscription/oauth-tokens".into(),
            format!("Freely/DesktopX/answer/openai/{ID}"),
            format!("Freely/Desktop/speech/aws-transcribe/{ID}/page-14"),
            format!("Freely/Desktop/speech/aws-transcribe/{ID}/page-01"),
            format!("Freely/Desktop/speech/google-cloud-speech/{ID}/unknown"),
            format!("Freely/Desktop/answer/custom/{HASH}/{ID}/extra"),
        ] {
            assert!(!is_windows_desktop_target(&target), "{target}");
        }
    }
}
