use super::{settings_control, PanelView};
use crate::native::meeting_accessibility::{Frame, Target};
use crate::preparation::Preparation;
use crate::settings_window::SettingsControl;
use crate::view::text;
use freely_mac_host::protocol::{LanguageSaveError, MeetingLanguage, WhisperLanguage};
use gpui::{div, prelude::*, Context, Div, WindowId};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WhisperLanguageControl {
    pub(crate) window: WindowId,
    pub(crate) selected: WhisperLanguage,
    revision: u64,
}

#[derive(Default)]
pub(crate) struct NextWhisperLanguage {
    revision: u64,
    pending: Option<(u64, WhisperLanguage)>,
    error: Option<LanguageSaveError>,
}

impl NextWhisperLanguage {
    pub(crate) fn recover(&mut self, draft: &mut Option<String>, saved: Option<&str>) {
        if self.error == Some(LanguageSaveError::ReloadRequired) {
            *draft = saved.map(str::to_owned);
            self.revision = self.revision.wrapping_add(1);
            self.error = None;
        }
    }

    pub(super) fn is_saving(&self) -> bool {
        self.pending.is_some()
    }

    pub(crate) fn blocks_start(&self) -> bool {
        self.is_saving() || self.error == Some(LanguageSaveError::ReloadRequired)
    }

    pub(crate) fn control(
        &self,
        window: WindowId,
        saved: &str,
        selected: WhisperLanguage,
    ) -> Option<WhisperLanguageControl> {
        (!self.blocks_start() && current_choice(saved) != Some(selected)).then_some(
            WhisperLanguageControl {
                window,
                selected,
                revision: self.revision,
            },
        )
    }

    pub(crate) fn begin(&mut self, control: WhisperLanguageControl, saved: &str) -> Option<u64> {
        if self.control(control.window, saved, control.selected) != Some(control) {
            return None;
        }
        self.revision = self.revision.wrapping_add(1);
        self.pending = Some((self.revision, control.selected));
        self.error = None;
        Some(self.revision)
    }

    pub(crate) fn finish(
        &mut self,
        request_id: u64,
        result: Result<WhisperLanguage, LanguageSaveError>,
        speech_draft: &mut Option<String>,
    ) -> bool {
        let Some((id, selected)) = self.pending else {
            return false;
        };
        if id != request_id {
            return false;
        }
        self.pending = None;
        match result {
            Ok(saved) if saved == selected => {
                // The preparation draft survives End and is submitted at the next Start.
                *speech_draft = Some(saved.preference().into());
            }
            Ok(_) => self.error = Some(LanguageSaveError::ReloadRequired),
            Err(error) => self.error = Some(error),
        }
        true
    }

    pub(crate) fn status(&self, language: MeetingLanguage) -> Option<&'static str> {
        let tr = |english, russian| text(language, english, russian);
        if self.is_saving() {
            return Some(tr("Saving Whisper language…", "Сохраняем язык Whisper…"));
        }
        match self.error {
            Some(LanguageSaveError::ReloadRequired) => Some(tr(
                "Hide and reopen Freely to reload the saved Whisper language.",
                "Скройте и снова откройте Freely, чтобы перечитать язык Whisper.",
            )),
            Some(LanguageSaveError::Busy | LanguageSaveError::SaveFailed) => Some(tr(
                "Could not save the Whisper language. Try again.",
                "Не удалось сохранить язык Whisper. Повторите попытку.",
            )),
            None => None,
        }
    }
}

fn current_choice(saved: &str) -> Option<WhisperLanguage> {
    #[cfg(feature = "whisper-local")]
    let saved = freely_stt::whisper_cpp::normalize_whisper_language(Some(saved))
        .ok()?
        .unwrap_or("auto");
    match saved {
        "auto" => Some(WhisperLanguage::Auto),
        "en" => Some(WhisperLanguage::English),
        "ru" => Some(WhisperLanguage::Russian),
        _ => None,
    }
}

pub(super) fn render(
    view: &PanelView,
    prep: &Preparation,
    id: WindowId,
    next_meeting: bool,
    accessibility: Option<&Frame>,
    cx: &Context<PanelView>,
) -> Div {
    let language = view.settings_language();
    let tr = |english, russian| text(language, english, russian);
    let saved = prep.choices.speech_language.as_deref().unwrap_or("en");
    let selected = current_choice(saved);
    let choices = [
        (
            WhisperLanguage::Auto,
            tr("Automatically detect", "Определять автоматически"),
            Target::SettingsSpeechLanguageAuto,
        ),
        (
            WhisperLanguage::English,
            tr("English", "Английский"),
            Target::SettingsSpeechLanguageEnglish,
        ),
        (
            WhisperLanguage::Russian,
            tr("Russian", "Русский"),
            Target::SettingsSpeechLanguageRussian,
        ),
    ];
    let mut content = div().flex().flex_col().gap_2().child(if next_meeting {
        tr(
            "Whisper speech language for the next meeting",
            "Язык распознавания Whisper на следующей встрече",
        )
    } else {
        tr("Whisper speech language", "Язык распознавания Whisper")
    });
    if next_meeting {
        let label = choices
            .iter()
            .find_map(|(choice, label, _)| (Some(*choice) == selected).then_some(*label))
            .unwrap_or(saved);
        let status = prep.next_whisper_language.status(language).map_or_else(
            || {
                format!(
                    "{} · {label}",
                    tr("Saved speech language", "Сохранённый язык речи")
                )
            },
            str::to_owned,
        );
        content = content.child(div().relative().text_sm().child(status.clone()).when_some(
            accessibility,
            |row, frame| {
                row.child(frame.marker(
                    Target::SettingsSpeechLanguageStatus,
                    status.clone(),
                    Some(status),
                ))
            },
        ));
    }
    content.child(
        div()
            .flex()
            .flex_wrap()
            .gap_2()
            .children(choices.into_iter().map(|(choice, label, target)| {
                let action = if next_meeting {
                    view.next_whisper_language_control(id, choice)
                        .map(SettingsControl::ChooseNextWhisperLanguage)
                } else {
                    (!prep.local_speech_busy())
                        .then_some(SettingsControl::ChooseSpeechLanguage(id, choice))
                };
                settings_control(
                    choice.preference(),
                    label,
                    selected == Some(choice),
                    action,
                    target,
                    accessibility,
                    cx,
                )
            })),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_whisper_language_waits_for_exact_reply_before_replacing_the_start_draft() {
        let id = WindowId::from(0x100000001u64);
        let mut speech_draft = Some("en-US".into());
        let mut state = NextWhisperLanguage::default();
        let edit = state
            .control(id, "en-US", WhisperLanguage::Russian)
            .unwrap();
        let request = state.begin(edit, "en-US").unwrap();
        assert!(state.blocks_start());
        assert!(!state.finish(request + 1, Ok(WhisperLanguage::Auto), &mut speech_draft));
        assert_eq!(speech_draft.as_deref(), Some("en-US"));
        assert!(state.finish(request, Ok(WhisperLanguage::Russian), &mut speech_draft));
        assert!(!state.blocks_start());
        assert_eq!(speech_draft.as_deref(), Some("ru"));
        assert_eq!(state.begin(edit, "ru"), None);

        let edit = state.control(id, "ru", WhisperLanguage::Auto).unwrap();
        let request = state.begin(edit, "ru").unwrap();
        assert!(state.finish(
            request,
            Err(LanguageSaveError::ReloadRequired),
            &mut speech_draft
        ));
        assert!(state.blocks_start());
        assert_eq!(speech_draft.as_deref(), Some("ru"));
    }

    #[cfg(feature = "whisper-local")]
    #[test]
    fn next_whisper_language_recognizes_legacy_locales_without_rewriting_them() {
        let id = WindowId::from(0x100000001u64);
        let state = NextWhisperLanguage::default();
        assert!(state
            .control(id, "en-US", WhisperLanguage::English)
            .is_none());
        assert!(state
            .control(id, "ru-RU", WhisperLanguage::Russian)
            .is_none());
        assert!(state.control(id, "AUTO", WhisperLanguage::Auto).is_none());
        assert!(state
            .control(id, "en-US", WhisperLanguage::Russian)
            .is_some());
    }
}
