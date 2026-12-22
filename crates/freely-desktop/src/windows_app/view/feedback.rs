//! Words for failures shown in the panel. A known failure gets plain copy and
//! a next step in both languages. Anything else keeps its original text as a
//! detail line, so a support request can still quote it exactly.
use super::Style;
use crate::windows_app::accessibility::{
    Frame as AccessibilityFrame, Target as AccessibilityTarget,
};
use crate::windows_app::session::isolated::MEETING_BUSY;
use freely_audio::AudioCaptureError;
use freely_desktop::kit;
use freely_desktop::theme::{text, Tone};
use freely_stt::ModelInstallError;
use gpui::{prelude::*, Div, SharedString};

/// A store may keep "summary\n\ndetail" so the panel can show both parts.
const DETAIL_SEPARATOR: &str = "\n\n";

/// Neutral words for an unknown failure. Not every page that shows one
/// offers Retry, so the next step comes from the page's own buttons.
const GENERIC: (&str, &str) = (
    "Freely could not finish this action.",
    "Freely не удалось выполнить действие.",
);

/// The catalog only lists bundled speech models; the panel writes this in
/// the language of the moment, so both forms are recognised.
const MODEL_NOT_BUNDLED: (&str, &str) = (
    "This speech model is not included in this version of Freely. Choose another model.",
    "Эта модель речи не входит в эту версию Freely. Выберите другую модель.",
);

/// Why a meeting's session did not start, in the words the session reports.
const START_FAILURES: [(&str, &str); 5] = [
    (
        "Could not confirm the saved meeting settings. Review them and start again.",
        "Не удалось подтвердить сохранённые настройки встречи. Проверьте их и начните снова.",
    ),
    (
        "Could not open the saved answer connection. Verify it and start again.",
        "Не удалось открыть сохранённое подключение ИИ. Проверьте его и начните снова.",
    ),
    (
        "Sign in to the Freely Grok Build account again before starting.",
        "Перед началом снова войдите в аккаунт Grok Build для Freely.",
    ),
    (
        "The Grok Build subscription no longer offers the selected model.",
        "Подписка Grok Build больше не предлагает выбранную модель.",
    ),
    (
        "Could not verify the selected Grok Build subscription. Reconnect and try again.",
        "Не удалось проверить подписку Grok Build. Подключите её снова и повторите попытку.",
    ),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Feedback {
    pub(super) title: SharedString,
    pub(super) detail: Option<SharedString>,
}

impl Feedback {
    /// The accessible name: the words on screen, in reading order.
    pub(super) fn label(&self) -> String {
        match &self.detail {
            Some(detail) => format!("{} {detail}", self.title),
            None => self.title.to_string(),
        }
    }
}

fn known(raw: &str) -> Option<(&'static str, &'static str)> {
    let transcription = freely_desktop::cloud_speech::reported_failure(raw)
        .or_else(|| freely_desktop::cloud_speech::local_failure(raw));
    if transcription.is_some() {
        return transcription;
    }
    let audio = |error: AudioCaptureError| error.to_string() == raw;
    let model = |error: ModelInstallError| error.to_string() == raw;
    Some(if audio(AudioCaptureError::Denied) {
        (
            "Windows blocked audio capture. Allow microphone access in Windows privacy settings, then try again.",
            "Windows запретил захват звука. Разрешите доступ к микрофону в параметрах конфиденциальности Windows и повторите попытку.",
        )
    } else if audio(AudioCaptureError::NoDevice) {
        (
            "The selected microphone is unavailable. Connect it or choose another microphone.",
            "Выбранный микрофон недоступен. Подключите его или выберите другой.",
        )
    } else if audio(AudioCaptureError::NoApplication) {
        (
            "The meeting app is not running. Open it, then choose it again.",
            "Приложение встречи не запущено. Откройте его и выберите снова.",
        )
    } else if audio(AudioCaptureError::InvalidFormat) {
        (
            "Freely cannot read audio from this device. Choose another device.",
            "Freely не может прочитать звук с этого устройства. Выберите другое устройство.",
        )
    } else if model(ModelInstallError::InvalidManifest) {
        (
            "This copy of Freely is damaged. Reinstall Freely.",
            "Эта копия Freely повреждена. Переустановите Freely.",
        )
    } else if raw.starts_with("The model needs ") {
        (
            "There is not enough free disk space for the speech model. Free some space, then try again.",
            "Недостаточно места на диске для модели речи. Освободите место и повторите попытку.",
        )
    } else if model(ModelInstallError::DownloadFailed) {
        (
            "The speech model download failed. Check your internet connection, then try again.",
            "Не удалось загрузить модель речи. Проверьте подключение к интернету и повторите попытку.",
        )
    } else if model(ModelInstallError::SizeMismatch) {
        (
            "The downloaded speech model is incomplete. Try again.",
            "Загруженная модель речи неполная. Повторите попытку.",
        )
    } else if model(ModelInstallError::ChecksumMismatch) {
        (
            "The speech model is damaged. Download it again.",
            "Модель речи повреждена. Загрузите её заново.",
        )
    } else if model(ModelInstallError::NotInstalled) {
        (
            "Download the speech model before you start.",
            "Перед началом загрузите модель речи.",
        )
    } else if model(ModelInstallError::Busy) {
        (
            "The speech model is already being prepared. Wait for it to finish or cancel it.",
            "Модель речи уже готовится. Дождитесь окончания или отмените подготовку.",
        )
    } else if model(ModelInstallError::PublicationFailed) {
        (
            "Freely could not save the speech model. Check that the disk is writable, then try again.",
            "Freely не удалось сохранить модель речи. Проверьте доступ к диску и повторите попытку.",
        )
    } else if model(ModelInstallError::UnsafeFile) {
        (
            "The speech model folder contains unexpected files. Download the model again.",
            "В папке модели речи есть посторонние файлы. Загрузите модель заново.",
        )
    } else if model(ModelInstallError::StorageUnavailable) {
        (
            "Freely cannot open the speech model folder. Check disk access and free space, then try again.",
            "Freely не может открыть папку модели речи. Проверьте доступ к диску и свободное место и повторите попытку.",
        )
    } else if model(ModelInstallError::Cancelled) {
        (
            "The speech model download was cancelled.",
            "Загрузка модели речи отменена.",
        )
    } else if raw == MODEL_NOT_BUNDLED.0 || raw == MODEL_NOT_BUNDLED.1 {
        MODEL_NOT_BUNDLED
    } else if raw == MEETING_BUSY {
        (
            "The meeting is still working on earlier actions. Wait a moment, then try again.",
            "Встреча ещё выполняет предыдущие действия. Подождите немного и повторите попытку.",
        )
    } else if raw == "Waiting for the previous meeting to exit." {
        (
            "The previous meeting is still ending. Wait a moment, then start again.",
            "Предыдущая встреча ещё завершается. Подождите немного и начните снова.",
        )
    } else if raw == "Could not start the Windows meeting process. Try starting the meeting again."
    {
        (
            "Freely couldn't open the meeting. Try again. If it keeps failing, restart Freely.",
            "Freely не удалось открыть встречу. Попробуйте ещё раз. Если не поможет, перезапустите Freely.",
        )
    } else if raw == "The Windows meeting settings changed. Review them and start again." {
        (
            "The meeting settings changed. Check them and start again.",
            "Настройки встречи изменились. Проверьте их и начните снова.",
        )
    } else if raw == "Install the official Grok Build helper and reconnect it before starting." {
        (
            "Install the official Grok Build app and connect it again before you start.",
            "Установите официальное приложение Grok Build и подключите его перед началом.",
        )
    } else {
        START_FAILURES.into_iter().find(|copy| copy.0 == raw)?
    })
}

/// Lower-case starts, OS error numbers and HRESULTs come from a library, not
/// from copy written for this panel.
fn technical(raw: &str) -> bool {
    raw.chars().next().is_some_and(char::is_lowercase)
        || raw.contains("os error")
        || raw.contains("0x")
}

pub(super) fn describe(raw: &str, russian: bool) -> Feedback {
    let pick = |(english, russian_copy): (&'static str, &'static str)| {
        SharedString::from(if russian { russian_copy } else { english })
    };
    if let Some((summary, detail)) = raw.split_once(DETAIL_SEPARATOR) {
        return Feedback {
            title: summary.to_owned().into(),
            detail: Some(detail.to_owned().into()),
        };
    }
    if let Some(copy) = known(raw) {
        return Feedback {
            title: pick(copy),
            detail: None,
        };
    }
    let cyrillic = raw.chars().any(|c| ('\u{0400}'..='\u{04FF}').contains(&c));
    if !raw.trim().is_empty() && cyrillic == russian && !technical(raw) {
        // Copy written for this panel in the current language.
        return Feedback {
            title: raw.to_owned().into(),
            detail: None,
        };
    }
    Feedback {
        title: pick(GENERIC),
        detail: (!raw.trim().is_empty()).then(|| raw.to_owned().into()),
    }
}

/// A failure banner at the place it happened. Its accessible text is the
/// window feedback status, when this page publishes one.
pub(super) fn failure_banner(
    style: Style,
    feedback: &Feedback,
    frame: Option<&AccessibilityFrame>,
) -> Div {
    let label = feedback.label();
    kit::banner(Tone::Danger, feedback.title.clone())
        .body_when(feedback.detail.clone())
        .build(style.theme)
        .when_some(frame, |banner, frame| {
            banner
                .relative()
                .child(frame.marker(AccessibilityTarget::WindowFeedback, label, None))
        })
}

/// An inline failure next to the control that caused it, with the original
/// text kept as a smaller line.
pub(super) fn failure_line(style: Style, feedback: &Feedback) -> Div {
    div_column()
        .child(kit::status_line(
            style.theme,
            Tone::Danger,
            feedback.title.clone(),
        ))
        .when_some(feedback.detail.clone(), |column, detail| {
            column.child(kit::help(style.theme, detail).text_size(text::caption()))
        })
}

fn div_column() -> Div {
    gpui::div().flex().flex_col().gap_1()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_failures_get_words_and_a_next_step_in_both_languages() {
        let raw = ModelInstallError::DownloadFailed.to_string();
        let english = describe(&raw, false);
        let russian = describe(&raw, true);
        assert!(english.title.contains("Check your internet connection"));
        assert!(russian.title.contains("Проверьте подключение"));
        assert_eq!(english.detail, None);
        let space = ModelInstallError::InsufficientSpace { required: 42 }.to_string();
        assert!(!describe(&space, false).title.contains("bytes"));
        assert!(describe(&AudioCaptureError::NoDevice.to_string(), true)
            .title
            .contains("микрофон"));
        for error in freely_stt::CloudSpeechError::ALL {
            let russian = describe(&error.to_string(), true);
            assert!(russian.title.contains("облачной расшифровки"));
            assert_eq!(russian.detail, None);
        }
    }

    #[test]
    fn a_meeting_that_could_not_start_says_why_in_the_current_language() {
        for raw in crate::windows_app::session::start_failures() {
            for (russian, generic) in [(false, GENERIC.0), (true, GENERIC.1)] {
                let shown = describe(&raw, russian);
                assert_ne!(shown.title.as_ref(), generic, "{raw}");
                assert_eq!(shown.detail, None);
                // Nobody has to know how the app is built to read them.
                for word in ["process", "helper", "Windows", "процесс"] {
                    assert!(!shown.title.contains(word), "{}", shown.title);
                }
            }
        }
    }

    #[test]
    fn a_command_the_busy_meeting_did_not_take_says_what_to_do_in_both_languages() {
        for (russian, next) in [(false, "try again"), (true, "повторите попытку")] {
            let feedback = describe(MEETING_BUSY, russian);
            assert!(feedback.title.contains(next), "{}", feedback.title);
            assert_eq!(feedback.detail, None);
        }
    }

    #[test]
    fn a_missing_bundled_model_reads_in_the_current_language() {
        for raw in [MODEL_NOT_BUNDLED.0, MODEL_NOT_BUNDLED.1] {
            assert_eq!(describe(raw, true).title.as_ref(), MODEL_NOT_BUNDLED.1);
            assert_eq!(describe(raw, false).title.as_ref(), MODEL_NOT_BUNDLED.0);
            assert_eq!(describe(raw, true).detail, None);
        }
    }

    #[test]
    fn copy_in_the_current_language_is_shown_as_written() {
        let english = "Settings changed. Review your choices and try again.";
        assert_eq!(describe(english, false).title.as_ref(), english);
        let russian = "Настройки изменились. Проверьте выбор и повторите попытку.";
        assert_eq!(describe(russian, true).title.as_ref(), russian);
    }

    #[test]
    fn other_failures_keep_the_original_text_as_detail() {
        let raw = "The system cannot find the file specified. (os error 2)";
        for russian in [false, true] {
            let feedback = describe(raw, russian);
            assert_eq!(
                feedback.detail.as_ref().map(SharedString::as_str),
                Some(raw)
            );
            assert_ne!(feedback.title.as_ref(), raw);
        }
        // English-only copy is wrapped for a Russian reader, not hidden.
        // The wrapper promises no retry the page may not offer.
        let english = describe("Settings changed. Try again.", true);
        assert_eq!(english.title.as_ref(), GENERIC.1);
        assert!(!GENERIC.0.contains("Try again") && !GENERIC.1.contains("Повторите"));
        assert_eq!(
            english.detail.as_ref().map(SharedString::as_str),
            Some("Settings changed. Try again.")
        );
        let split = describe("Could not save.\n\nAccess is denied.", false);
        assert_eq!(split.title.as_ref(), "Could not save.");
        assert_eq!(
            split.detail.as_ref().map(SharedString::as_str),
            Some("Access is denied.")
        );
        assert_eq!(split.label(), "Could not save. Access is denied.");
    }
}
