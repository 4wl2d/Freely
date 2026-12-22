use super::settings_pages::{labelled, row, settings_segment};
use super::PanelView;
use crate::appearance::theme;
use crate::native::meeting_accessibility::{ControlState, Frame, Target};
use crate::preparation::Preparation;
use crate::settings_window::SettingsControl;
use crate::view::text;
use freely_desktop::kit;
use freely_desktop::theme::Tone;
use freely_mac_host::protocol::{LanguageSaveError, MeetingLanguage, WhisperLanguage};
use gpui::{prelude::*, Context, Div, SharedString, WindowId};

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

    pub(crate) fn is_saving(&self) -> bool {
        self.pending.is_some()
    }

    pub(crate) fn blocks_start(&self) -> bool {
        self.is_saving() || self.needs_reload()
    }

    /// Only a fresh read of the saved settings settles the last save.
    pub(crate) fn needs_reload(&self) -> bool {
        self.error == Some(LanguageSaveError::ReloadRequired)
    }

    pub(crate) fn control(
        &self,
        window: WindowId,
        saved: &str,
        selected: WhisperLanguage,
    ) -> Option<WhisperLanguageControl> {
        (!self.blocks_start() && saved_choice(saved) != Some(selected)).then_some(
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

    /// The save's progress or problem. `in_settings` picks the recovery
    /// copy for the Settings window, which cannot reread settings itself.
    pub(crate) fn status(&self, language: MeetingLanguage, in_settings: bool) -> Option<String> {
        let tr = |english, russian| text(language, english, russian);
        if self.is_saving() {
            return Some(tr("Saving the speech language…", "Сохраняем язык речи…").into());
        }
        match self.error {
            Some(LanguageSaveError::ReloadRequired) => {
                Some(crate::view::reload_copy(in_settings, language).into())
            }
            Some(LanguageSaveError::Busy | LanguageSaveError::SaveFailed) => Some(
                tr(
                    "Couldn't save the speech language. Try again.",
                    "Не удалось сохранить язык речи. Повторите попытку.",
                )
                .into(),
            ),
            None => None,
        }
    }
}

/// The speech language drafted for the next meeting, as the setup pages
/// show it. A missing draft is English, as in Settings.
pub(crate) fn draft_choice(prep: &Preparation) -> Option<WhisperLanguage> {
    saved_choice(prep.choices.speech_language.as_deref().unwrap_or("en"))
}

/// Short names for the setup segmented control and summaries.
pub(crate) fn short_label(choice: WhisperLanguage, language: MeetingLanguage) -> &'static str {
    match choice {
        WhisperLanguage::Auto => text(language, "Auto", "Авто"),
        WhisperLanguage::English => text(language, "English", "Английский"),
        WhisperLanguage::Russian => text(language, "Russian", "Русский"),
    }
}

/// The language a saved value stands for, or None for one Freely has no
/// name for.
pub(crate) fn saved_choice(saved: &str) -> Option<WhisperLanguage> {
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
    let theme = theme();
    let language = view.settings_language();
    let tr = |english, russian| text(language, english, russian);
    let saved = prep.choices.speech_language.as_deref().unwrap_or("en");
    let selected = saved_choice(saved);
    let choices = [
        (
            WhisperLanguage::Auto,
            tr("Detect", "Определять"),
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
    let action = |choice: WhisperLanguage| {
        if next_meeting {
            view.next_whisper_language_control(id, choice)
                .map(SettingsControl::ChooseNextWhisperLanguage)
        } else {
            (!prep.local_speech_busy() && selected != Some(choice))
                .then_some(SettingsControl::ChooseSpeechLanguage(id, choice))
        }
    };
    // The current language reads as selected; the group is dimmed only
    // while no language can be chosen.
    let available = choices.iter().any(|(choice, ..)| action(*choice).is_some());
    let title = tr("Speech language", "Язык речи");
    let state = &prep.next_whisper_language;
    // The chosen segment already shows the saved language. A line is drawn
    // only for a save in progress or its problem; VoiceOver always has the
    // whole status on the label.
    let visible = if next_meeting {
        state.status(language, view.settings.is_some())
    } else {
        None
    };
    let spoken = next_meeting.then(|| {
        visible.clone().unwrap_or_else(|| {
            let label = choices
                .iter()
                .find_map(|(choice, label, _)| (Some(*choice) == selected).then_some(*label))
                .unwrap_or(saved);
            format!(
                "{} · {label}",
                tr("Saved speech language", "Сохранённый язык речи")
            )
        })
    });
    let label = kit::row_text(theme, title, None::<SharedString>)
        .relative()
        .when_some(accessibility.zip(spoken), |label, (frame, spoken)| {
            label.child(frame.marker(
                Target::SettingsSpeechLanguageStatus,
                spoken.clone(),
                Some(spoken),
            ))
        });
    let segments = kit::segmented(theme)
        .flex_wrap()
        .children(choices.into_iter().map(|(choice, label, target)| {
            let current = selected == Some(choice);
            let action = action(choice);
            settings_segment(
                SharedString::from(format!("whisper-language-{}", choice.preference())),
                label,
                current,
                action,
                cx,
            )
            .when_some(accessibility, |segment, frame| {
                segment.child(frame.settings_state_marker(
                    target,
                    label.to_owned(),
                    None,
                    action,
                    ControlState::option(current, available),
                ))
            })
        }));
    row()
        .child(labelled(label, segments))
        .when_some(visible, |row, status| {
            row.child(if state.is_saving() {
                kit::working_line(theme, "whisper-language-saving", status)
            } else {
                let tone = if state.needs_reload() {
                    Tone::Warning
                } else {
                    Tone::Danger
                };
                kit::status_line(theme, tone, status)
            })
        })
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
