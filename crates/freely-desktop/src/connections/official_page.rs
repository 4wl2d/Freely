//! The pages of a provider where people get what a connection needs, the same
//! ones in both apps. A fixed list, so nothing typed or received ever chooses
//! an address.
use freely_storage::{ApiAnswerProvider, CloudSpeechProvider};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OfficialPage {
    ApiKey(ApiAnswerProvider),
    SpeechKey(SpeechConsole),
    ChatGptUsage,
    GrokBuild,
    Ollama,
}

/// Where the key of a speech service is made that answers do not use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpeechConsole {
    Deepgram,
    AssemblyAi,
    ElevenLabs,
    Aws,
    GoogleCloud,
    Azure,
    YandexCloud,
}

impl OfficialPage {
    /// Where the key of a speech service is made. A server of one's own has
    /// no such page.
    pub fn speech_key(provider: CloudSpeechProvider) -> Option<Self> {
        Some(match provider {
            CloudSpeechProvider::OpenAiRealtime => Self::ApiKey(ApiAnswerProvider::OpenAi),
            CloudSpeechProvider::MistralVoxtral => Self::ApiKey(ApiAnswerProvider::Mistral),
            CloudSpeechProvider::GroqWhisper => Self::ApiKey(ApiAnswerProvider::Groq),
            CloudSpeechProvider::Deepgram => Self::SpeechKey(SpeechConsole::Deepgram),
            CloudSpeechProvider::AssemblyAi => Self::SpeechKey(SpeechConsole::AssemblyAi),
            CloudSpeechProvider::ElevenLabs => Self::SpeechKey(SpeechConsole::ElevenLabs),
            CloudSpeechProvider::AwsTranscribe => Self::SpeechKey(SpeechConsole::Aws),
            CloudSpeechProvider::GoogleCloudSpeech => Self::SpeechKey(SpeechConsole::GoogleCloud),
            CloudSpeechProvider::AzureFast => Self::SpeechKey(SpeechConsole::Azure),
            CloudSpeechProvider::YandexSpeechKit => Self::SpeechKey(SpeechConsole::YandexCloud),
            CloudSpeechProvider::OpenAiCompatibleTranscription => return None,
        })
    }

    /// The page to show in the default browser.
    pub fn url(self) -> &'static str {
        match self {
            Self::ApiKey(provider) => match provider {
                ApiAnswerProvider::OpenAi => "https://platform.openai.com/api-keys",
                ApiAnswerProvider::Anthropic => "https://platform.claude.com/settings/keys",
                ApiAnswerProvider::Gemini => "https://aistudio.google.com/apikey",
                ApiAnswerProvider::Xai => "https://console.x.ai",
                ApiAnswerProvider::DeepSeek => "https://platform.deepseek.com/api_keys",
                ApiAnswerProvider::Mistral => "https://console.mistral.ai/api-keys",
                ApiAnswerProvider::Groq => "https://console.groq.com/keys",
                ApiAnswerProvider::OpenRouter => "https://openrouter.ai/settings/keys",
            },
            Self::SpeechKey(console) => match console {
                SpeechConsole::Deepgram => "https://console.deepgram.com",
                SpeechConsole::AssemblyAi => "https://www.assemblyai.com/dashboard/api-keys",
                SpeechConsole::ElevenLabs => "https://elevenlabs.io/app/developers/api-keys",
                SpeechConsole::Aws => "https://console.aws.amazon.com/iam",
                SpeechConsole::GoogleCloud => "https://console.cloud.google.com",
                SpeechConsole::Azure => "https://portal.azure.com",
                SpeechConsole::YandexCloud => "https://console.yandex.cloud",
            },
            Self::ChatGptUsage => "https://chatgpt.com/settings/usage",
            Self::GrokBuild => "https://docs.x.ai/build/overview",
            Self::Ollama => "https://ollama.com/download",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_page_has_a_secure_address_of_its_own() {
        let speech = CloudSpeechProvider::catalog()
            .filter_map(OfficialPage::speech_key)
            // A service that also answers has one page for both.
            .filter(|page| matches!(page, OfficialPage::SpeechKey(_)));
        let mut addresses: Vec<_> = ApiAnswerProvider::ALL
            .into_iter()
            .map(OfficialPage::ApiKey)
            .chain(speech)
            .chain([
                OfficialPage::ChatGptUsage,
                OfficialPage::GrokBuild,
                OfficialPage::Ollama,
            ])
            .map(OfficialPage::url)
            .collect();
        assert!(addresses.iter().all(|url| url.starts_with("https://")));
        let all = addresses.len();
        addresses.sort_unstable();
        addresses.dedup();
        assert_eq!(addresses.len(), all);
    }

    #[test]
    fn every_speech_service_but_your_own_server_says_where_its_key_is_made() {
        for provider in CloudSpeechProvider::catalog() {
            let own_server = provider == CloudSpeechProvider::OpenAiCompatibleTranscription;
            assert_eq!(OfficialPage::speech_key(provider).is_none(), own_server);
        }
    }
}
