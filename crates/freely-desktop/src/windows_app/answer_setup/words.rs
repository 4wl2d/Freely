//! What went wrong with a connection, in words people can act on. An
//! unknown failure keeps its own words, so nothing is lost.
use super::super::settings_window::parts;
use super::super::view::Style;
use super::{AnswerSource, NO_ADDRESS, NO_MODELS};
use freely_desktop::answer_check::{self, Issue};
use freely_llm::LocalAnswerError;
use freely_storage::LocalAnswerProfile;

/// The words for a typed failure of an API provider or a custom server.
pub(super) fn issue(source: AnswerSource, issue: Issue, russian: bool) -> String {
    let pick = |en: &str, ru: &str| (if russian { ru } else { en }).to_owned();
    match (source, issue) {
        (AnswerSource::Api(provider), Issue::Authentication) => {
            let provider = provider.label();
            pick(
                &format!("{provider} didn't accept this key. Check it and try again."),
                &format!("{provider} не принял этот ключ. Проверьте его и повторите попытку."),
            )
        }
        (AnswerSource::Api(provider), Issue::Unreachable) => {
            let provider = provider.label();
            pick(
                &format!("{provider} didn't answer. Check your internet connection and try again."),
                &format!("{provider} не ответил. Проверьте интернет и повторите попытку."),
            )
        }
        (AnswerSource::Custom, Issue::Authentication) => pick(
            "The server didn't accept this key. Check it and try again.",
            "Сервер не принял этот ключ. Проверьте его и повторите попытку.",
        ),
        // It may be on this PC or in the office, so the internet is not the
        // only suspect.
        (AnswerSource::Custom, Issue::Unreachable) => pick(
            "The server didn't respond. Check its address and your internet connection, then try again.",
            "Сервер не ответил. Проверьте его адрес и интернет и повторите попытку.",
        ),
        _ => answer_check::message(issue, russian).to_owned(),
    }
}

/// What a server app on this PC lacks, which only the app itself settles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::windows_app) enum Lack {
    Running,
    Models,
    /// It may send a question elsewhere.
    Cloud,
    /// It cannot say whether it does.
    CloudStatus,
}

impl Lack {
    pub(in crate::windows_app) fn of(raw: &str) -> Option<Self> {
        if raw == NO_MODELS {
            return Some(Self::Models);
        }
        [
            (LocalAnswerError::Network, Self::Running),
            (LocalAnswerError::TimedOut, Self::Running),
            (LocalAnswerError::CloudEnabled, Self::Cloud),
            (LocalAnswerError::CloudStatusUnavailable, Self::CloudStatus),
        ]
        .into_iter()
        .find_map(|(error, lack)| (error.to_string() == raw).then_some(lack))
    }

    /// The headline and the way out.
    pub(in crate::windows_app) fn copy(
        self,
        profile: LocalAnswerProfile,
        style: Style,
    ) -> (String, &'static str) {
        let name = AnswerSource::Local(profile).name();
        let title = |en: String, ru: String| if style.russian() { ru } else { en };
        match self {
            Self::Running => (
                title(
                    format!("{name} isn't answering"),
                    format!("{name} не отвечает"),
                ),
                starting(profile, style),
            ),
            Self::Models => (
                title(
                    format!("{name} has no models yet"),
                    format!("В {name} пока нет моделей"),
                ),
                style.t(
                    "Download one in the app, then try again.",
                    "Скачайте модель в приложении и повторите попытку.",
                ),
            ),
            Self::Cloud => (
                title(
                    format!("{name} may use the cloud"),
                    format!("{name} может работать через облако"),
                ),
                style.t(
                    "Turn off its cloud features, then try again.",
                    "Отключите в нём облачные функции и повторите попытку.",
                ),
            ),
            Self::CloudStatus => (
                title(format!("Update {name}"), format!("Обновите {name}")),
                style.t(
                    "Freely can't confirm that this version stays offline. Update it, then try again.",
                    "Freely не может убедиться, что эта версия работает без облака. Обновите её и повторите попытку.",
                ),
            ),
        }
    }
}

/// How to get the app's server going.
pub(in crate::windows_app) fn starting(profile: LocalAnswerProfile, style: Style) -> &'static str {
    match profile {
        LocalAnswerProfile::Ollama => style.t(
            "Open Ollama. Its server starts with the app.",
            "Откройте Ollama. Сервер запустится вместе с приложением.",
        ),
        LocalAnswerProfile::LmStudio => style.t(
            "Open LM Studio and turn on the server in Developer.",
            "Откройте LM Studio и включите сервер в разделе Developer.",
        ),
        LocalAnswerProfile::LlamaServer => style.t(
            "Start llama-server from a terminal with the model you want.",
            "Запустите llama-server из терминала с нужной моделью.",
        ),
    }
}

/// The words for the failure an editor holds.
pub(in crate::windows_app) fn failure(source: AnswerSource, raw: &str, style: Style) -> String {
    if raw == NO_MODELS {
        return match source {
            AnswerSource::Local(_) => style.t(
                "The server has no models yet. Download one in its app, then try again.",
                "На сервере пока нет моделей. Скачайте модель в его приложении и повторите попытку.",
            ),
            AnswerSource::Api(_) => style.t(
                "This account lists no available models. Check model access with your provider.",
                "У этого аккаунта нет доступных моделей. Проверьте права доступа у провайдера.",
            ),
            AnswerSource::Custom => style.t(
                "The server lists no models. Check its address, then try again.",
                "Сервер не показал ни одной модели. Проверьте адрес и повторите попытку.",
            ),
        }
        .into();
    }
    if raw == NO_ADDRESS {
        return style
            .t(
                "Enter the full address, starting with https://. On this PC, http:// works too.",
                "Введите полный адрес, начиная с https://. На этом компьютере подойдёт и http://.",
            )
            .into();
    }
    if let AnswerSource::Local(profile) = source {
        if let Some(words) = local(profile, raw, style.russian()) {
            return words;
        }
    }
    parts::localized(raw, style.russian())
}

/// A failure that nobody has words for says first, in the person's own
/// language, that the step didn't work. Any other one stays as it is.
pub(super) fn unexpected(source: AnswerSource, raw: String, russian: bool) -> String {
    let failure = parts::failure(&raw, russian);
    match (source, failure.detail) {
        // An app on this PC has its own words, found by what it said.
        (AnswerSource::Local(profile), _) if local(profile, &raw, russian).is_some() => raw,
        (_, Some(detail)) => format!("{}. {detail}", failure.title),
        (_, None) => raw,
    }
}

/// Freely sends no key to an app on this PC, but it does to a server of the
/// person's own.
pub(in crate::windows_app) fn wants_a_key(profile: LocalAnswerProfile, russian: bool) -> String {
    let name = AnswerSource::Local(profile).name();
    if russian {
        format!("{name} требует ключ, а приложениям на этом компьютере Freely его не отправляет. Выберите «Свой сервер» и введите ключ там.")
    } else {
        format!("{name} wants a key, and Freely sends none to apps on this PC. Choose Custom server and enter the key there.")
    }
}

fn local(profile: LocalAnswerProfile, raw: &str, russian: bool) -> Option<String> {
    use LocalAnswerError as Error;
    let is = |errors: &[Error]| errors.iter().any(|error| error.to_string() == raw);
    let say = |en: &str, ru: &str| Some((if russian { ru } else { en }).to_owned());
    if is(&[Error::Network, Error::TimedOut]) {
        let name = AnswerSource::Local(profile).name();
        return Some(if russian {
            format!("{name} больше не отвечает. Проверьте, что приложение открыто, и повторите.")
        } else {
            format!("{name} stopped answering. Check that it is open, then try again.")
        });
    }
    if is(&[Error::InvalidEndpoint]) {
        return say(
            "Use an address on this PC that starts with http://127.0.0.1 or http://localhost.",
            "Укажите адрес на этом компьютере, начинающийся с http://127.0.0.1 или http://localhost.",
        );
    }
    if is(&[Error::CloudEnabled]) {
        return say(
            "Turn off cloud features in Ollama, then try again.",
            "Отключите облачные функции Ollama и повторите попытку.",
        );
    }
    if is(&[Error::CloudStatusUnavailable]) {
        return say(
            "Freely couldn't confirm that Ollama stays offline. Update Ollama, then try again.",
            "Не удалось убедиться, что Ollama работает без облака. Обновите Ollama и повторите попытку.",
        );
    }
    if is(&[Error::RateLimited]) {
        return Some(answer_check::message(Issue::RateLimit, russian).into());
    }
    if is(&[
        Error::MissingCredential,
        Error::Unauthorized { status: 401 },
    ]) {
        return Some(wants_a_key(profile, russian));
    }
    if is(&[
        Error::InvalidConfiguration,
        Error::UnsupportedImage,
        Error::ContextTooLarge,
        Error::OutputTooLarge,
        Error::NoAnswer,
        Error::Rejected { status: 400 },
        Error::Rejected { status: 413 },
        Error::Rejected { status: 422 },
    ]) {
        return say(
            "This model couldn't answer the test. Choose another model or check it in the server app.",
            "Модель не прошла проверку. Выберите другую модель или проверьте её в приложении сервера.",
        );
    }
    if is(&[Error::Rejected { status: 404 }]) {
        return say(
            "This model isn't loaded on the server. Load it in the server app or choose another model.",
            "Эта модель не загружена на сервере. Загрузите её в приложении сервера или выберите другую.",
        );
    }
    if is(&[
        Error::MalformedResponse,
        Error::MalformedStream,
        Error::Interrupted,
    ]) {
        return say(
            "The server's reply was incomplete or not in the expected format. Check that the address leads to Ollama, LM Studio or llama-server, then try again.",
            "Ответ сервера оборвался или пришёл не в том формате. Проверьте, что адрес ведёт к Ollama, LM Studio или llama-server, и повторите попытку.",
        );
    }
    let status = (400..600).find(|status| is(&[Error::Rejected { status: *status }]))?;
    Some(if russian {
        format!("Локальный сервер отклонил запрос (HTTP {status}). Проверьте его журнал и повторите попытку.")
    } else {
        format!(
            "The local server refused the request (HTTP {status}). Check its log, then try again."
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_storage::{ApiAnswerProvider, InterfaceLanguage};

    #[test]
    fn a_failure_of_a_local_app_names_the_app_and_the_way_out() {
        let english = Style::for_tests(InterfaceLanguage::English);
        let russian = Style::for_tests(InterfaceLanguage::Russian);
        let raw = LocalAnswerError::Network.to_string();
        let lack = Lack::of(&raw).unwrap();
        let (title, way_out) = lack.copy(LocalAnswerProfile::LmStudio, english);
        assert_eq!(title, "LM Studio isn't answering");
        assert!(way_out.contains("Developer"));
        assert_eq!(Lack::of(NO_MODELS), Some(Lack::Models));
        assert_eq!(Lack::of("something else"), None);

        let source = AnswerSource::Local(LocalAnswerProfile::Ollama);
        assert!(failure(source, &raw, english).starts_with("Ollama stopped answering"));
        let refused = LocalAnswerError::Rejected { status: 503 }.to_string();
        assert!(failure(source, &refused, russian).contains("HTTP 503"));
        // What nobody has words for is shown as it came.
        assert_eq!(failure(source, "Disk is full", russian), "Disk is full");
    }

    #[test]
    fn a_failure_without_words_says_first_that_the_step_did_not_work() {
        let openai = AnswerSource::Api(ApiAnswerProvider::OpenAi);
        assert_eq!(
            unexpected(openai, "Disk is full".into(), true),
            "Не удалось выполнить этот шаг. Disk is full"
        );
        // These are found by what they say, so they stay as they are.
        let known = "The connection test stopped unexpectedly.";
        assert_eq!(unexpected(openai, known.into(), true), known);
        let local = AnswerSource::Local(LocalAnswerProfile::Ollama);
        let raw = LocalAnswerError::MalformedStream.to_string();
        assert_eq!(unexpected(local, raw.clone(), true), raw);
        assert!(unexpected(local, "Disk is full".into(), false).starts_with("Could not"));
    }

    #[test]
    fn a_failure_of_a_custom_server_is_told_in_both_languages() {
        use freely_desktop::custom_answer::DesktopCustomAnswerError as Error;
        let style = Style::for_tests(InterfaceLanguage::Russian);
        for raw in [
            Error::SelectionChanged.to_string(),
            Error::ReloadRequired.to_string(),
            Error::CredentialCleanupFailed.to_string(),
            "The custom connection changed. Re-enter its API key.".into(),
        ] {
            let told = failure(AnswerSource::Custom, &raw, style);
            assert!(!told.contains(&raw), "{told}");
        }
    }

    #[test]
    fn a_refused_key_names_who_refused_it() {
        let openai = AnswerSource::Api(ApiAnswerProvider::OpenAi);
        assert!(issue(openai, Issue::Authentication, false).starts_with("OpenAI didn't accept"));
        assert!(issue(AnswerSource::Custom, Issue::Authentication, true).starts_with("Сервер"));
        assert_eq!(
            issue(openai, Issue::Billing, false),
            answer_check::message(Issue::Billing, false)
        );
    }
}
