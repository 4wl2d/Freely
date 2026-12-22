//! Shared microphone, application and model controls for preparation and Sound and speech.
use super::page::{self, trouble, Adaptive, Named, Sides, ROW_REACH};
use super::{known_app, AppKind, Choice, LocalSpeechStatus, Preparation, SetupChoice};
use crate::appearance::theme;
use crate::model::{ModelAction, ModelControlOrigin, ModelPreparation, ModelState};
use crate::native::meeting_accessibility::{ControlState, Frame as AccessibilityFrame, Target};
use crate::settings_window::SettingsControl;
use crate::view::{meant, text, whisper_language, PanelView};
use crate::Message;
use freely_desktop::icons::{icon_sized, Icon};
use freely_desktop::kit::{self, Mark, Role, Size};
use freely_desktop::local_speech::{
    whisper_models, WhisperModel, WhisperPrecision, WhisperProfile, WHISPER_ENGINE_LINKED,
};
use freely_desktop::theme::{space, Tone};
use freely_mac_host::protocol::{
    MeetingLanguage, MeetingMicrophone, MeetingSystemAudio, WhisperLanguage,
};
use freely_storage::DesktopLocalSpeechModel;
use freely_stt::ModelInstallError;
use gpui::{div, prelude::*, px, rems, rgb, Div, SharedString, Stateful, WindowId};
use std::time::Duration;
use tokio::sync::mpsc::UnboundedSender;

pub(super) struct ChoiceList<'a> {
    pub(super) prep: &'a Preparation,
    pub(super) origin: ModelControlOrigin,
    pub(super) accessibility: Option<&'a AccessibilityFrame>,
    pub(super) send: &'a UnboundedSender<Message>,
    /// The Settings window holds the choices this page shares with it, so
    /// the page's own choices wait, readable and dimmed, until it closes.
    pub(super) held: bool,
}

impl ChoiceList<'_> {
    fn tr(&self, english: &'static str, russian: &'static str) -> &'static str {
        text(self.prep.choices.interface_language, english, russian)
    }

    /// The group name and selection state VoiceOver reads with a choice.
    fn describe(&self, value: &Choice) -> (&'static str, bool) {
        let prep = self.prep;
        match value {
            Choice::Microphone(mic) => (
                self.tr("Microphone", "Микрофон"),
                *mic == prep.choices.microphone,
            ),
            Choice::SystemAudio(audio) => (
                self.tr("Meeting audio", "Звук встречи"),
                *audio == prep.choices.system_audio,
            ),
            Choice::Model(model) => (
                self.tr("Speech model", "Модель речи"),
                *model == prep.local_speech,
            ),
            Choice::SpeechLanguage(choice) => (
                self.tr("Speech language", "Язык речи"),
                whisper_language::draft_choice(prep) == Some(*choice),
            ),
            Choice::TranscriptionOnly(selected) => (
                self.tr("This meeting", "Эта встреча"),
                *selected == prep.transcription_only,
            ),
            Choice::ToggleSection(section) => ("", Some(*section) == prep.expanded),
            Choice::ToggleAllModels => ("", prep.all_whisper_variants),
            Choice::ToggleMoreApps => ("", prep.more_apps),
            Choice::ToggleConnections => ("", prep.more_connections),
            _ => ("", false),
        }
    }

    /// Whether a disclosure's controls are showing.
    pub(super) fn expanded(&self, value: &Choice) -> bool {
        matches!(
            value,
            Choice::ToggleSection(_)
                | Choice::ToggleAllModels
                | Choice::ToggleMoreApps
                | Choice::ToggleConnections
        ) && self.describe(value).1
    }

    /// Choices are inert while a start is pending, while Settings holds
    /// them, or while the model is saving.
    pub(super) fn inert(&self, value: &Choice) -> bool {
        self.held
            || self.prep.submitting
            || (matches!(
                value,
                Choice::Model(_) | Choice::ConfirmModel(_) | Choice::SpeechLanguage(_)
            ) && self.prep.local_speech_busy())
    }

    /// Attaches the click and the retained VoiceOver action to a control.
    /// While Freely is busy the control stays readable, dimmed, with its
    /// state, and ignores presses.
    pub(super) fn bind(
        &self,
        control: Stateful<Div>,
        id: &SharedString,
        name: String,
        value: Choice,
        state: ControlState,
    ) -> Stateful<Div> {
        let inert = self.inert(&value);
        let choice = SetupChoice {
            origin: self.origin,
            revision: self.prep.choice_revision,
            value,
        };
        let control = control
            .relative()
            .when_some(self.accessibility, |control, frame| {
                control.child(frame.choice_marker_with_state(
                    format!("freely-{id}"),
                    name,
                    choice.clone(),
                    state.enabled(!inert),
                ))
            });
        if inert {
            return control.cursor_default().tab_stop(false);
        }
        let send = self.send.clone();
        control.on_click(move |press, _, _| {
            if meant(press) {
                let _ = send.send(Message::SetupChoice(choice.clone()));
            }
        })
    }

    /// The group and label VoiceOver reads. A selection is read from the
    /// control's radio state, and a disclosure's from its expanded state.
    pub(super) fn spoken(&self, value: &Choice, label: &str) -> String {
        let (group, _) = self.describe(value);
        if group.is_empty() {
            label.to_owned()
        } else {
            format!("{group} · {label}")
        }
    }

    /// A selectable row with a radio mark, its title and an optional detail.
    pub(super) fn row(
        &self,
        id: impl Into<SharedString>,
        title: impl Into<SharedString>,
        detail: Option<SharedString>,
        value: Choice,
    ) -> Stateful<Div> {
        self.row_with(id, title, detail, None, value)
    }

    /// A selectable row with more under its detail, such as the progress of
    /// the download it names, and whether that shows anything now.
    fn row_with(
        &self,
        id: impl Into<SharedString>,
        title: impl Into<SharedString>,
        detail: Option<SharedString>,
        more: Option<(Div, bool)>,
        value: Choice,
    ) -> Stateful<Div> {
        let title = title.into();
        let (more, tall) = more.unzip();
        let words = page::row_text(title.clone(), detail.clone()).children(more);
        self.selectable(id.into(), title, detail, words, tall == Some(true), value)
    }

    /// A selectable row that ends with the button that changes what it names.
    pub(super) fn changeable_row(
        &self,
        id: &'static str,
        title: impl Into<SharedString>,
        detail: Option<SharedString>,
        change: Option<Stateful<Div>>,
        value: Choice,
    ) -> Stateful<Div> {
        let title = title.into();
        let words = page::row_text(title.clone(), detail.clone());
        // The button lies on the row, and pressing it does not choose the row.
        let words = page::chosen_words(words, change.map(|change| change.occlude()));
        self.selectable(id.into(), title, detail, words, false, value)
    }

    fn selectable(
        &self,
        id: SharedString,
        title: SharedString,
        detail: Option<SharedString>,
        words: impl IntoElement,
        tall: bool,
        value: Choice,
    ) -> Stateful<Div> {
        let (_, selected) = self.describe(&value);
        let inert = self.inert(&value);
        // VoiceOver hears the selection from the radio state, so the name
        // keeps the group and the visible words. A model is told apart by
        // its technical name, which is in the detail.
        let mut name = self.spoken(&value, &title);
        if let Some(detail) = detail
            .as_ref()
            .filter(|_| matches!(value, Choice::Model(_)))
        {
            name = format!("{name} · {detail}");
        }
        let row = match tall {
            true => kit::tall_choice_row,
            false => kit::choice_row,
        };
        let row = row(theme(), id.clone(), Mark::Radio, selected, inert)
            .child(words)
            .child(page::row_bounds());
        self.bind(row, &id, name, value, ControlState::radio(selected))
    }

    /// A row that opens another page or editor. Its words start where those
    /// of the rows with a mark do, with `glyph` in the place of the mark.
    pub(super) fn link(
        &self,
        id: &'static str,
        glyph: Option<Icon>,
        title: impl Into<SharedString>,
        detail: Option<SharedString>,
        name: String,
        value: Choice,
    ) -> Stateful<Div> {
        let id = SharedString::from(id);
        let row = kit::choice_row(
            theme(),
            id.clone(),
            Mark::Disclosure,
            false,
            self.inert(&value),
        )
        .child(div().flex_none().size(rems(1.)).children(
            glyph.map(|glyph| icon_sized(glyph, rems(1.)).text_color(rgb(theme().palette.muted))),
        ))
        .child(page::row_text(title, detail));
        self.bind(page::opens(row), &id, name, value, ControlState::button())
    }

    /// A row without a detail line.
    fn button(
        &self,
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        value: Choice,
    ) -> Stateful<Div> {
        self.row(id, label, None, value)
    }

    /// A push button that sends a choice, such as Refresh or Retry.
    pub(super) fn action(
        &self,
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        role: Role,
        glyph: Option<Icon>,
        value: Choice,
    ) -> Stateful<Div> {
        let label = label.into();
        let name = self.spoken(&value, &label);
        self.named_action(id, label, name, role, glyph, value)
    }

    /// An action whose spoken name adds context to a short visible label,
    /// such as "Reconnect · Transcription".
    pub(super) fn named_action(
        &self,
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        name: String,
        role: Role,
        glyph: Option<Icon>,
        value: Choice,
    ) -> Stateful<Div> {
        let id = id.into();
        let mut button = kit::button(id.clone(), label)
            .role(role)
            .size(if role == Role::Quiet {
                Size::Small
            } else {
                Size::Regular
            })
            .disabled(self.inert(&value));
        if let Some(glyph) = glyph {
            button = button.icon(glyph);
        }
        self.bind(
            button.build(theme()).max_w_full(),
            &id,
            name,
            value,
            ControlState::button(),
        )
    }

    /// A row that shows or hides more of a list in place, such as More apps.
    /// Its arrow stands where the other rows have their mark. VoiceOver
    /// hears whether it is expanded. The choice never changes, so its node
    /// survives the press.
    pub(super) fn disclosure(
        &self,
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        value: Choice,
    ) -> Stateful<Div> {
        let id = id.into();
        let label = label.into();
        let expanded = self.expanded(&value);
        let arrow = if expanded {
            Icon::ChevronUp
        } else {
            Icon::ChevronDown
        };
        let row = kit::choice_row(
            theme(),
            id.clone(),
            Mark::Disclosure,
            false,
            self.inert(&value),
        )
        .child(
            icon_sized(arrow, rems(1.))
                .flex_none()
                .text_color(rgb(theme().palette.muted)),
        )
        .child(page::row_text(label.clone(), None))
        .child(page::row_bounds());
        self.bind(
            row,
            &id,
            label.into(),
            value,
            ControlState::disclosure(expanded),
        )
    }

    /// A small secondary button inside a row, such as the fix for what the
    /// row says is wrong. `name` adds context to the short label.
    pub(super) fn small_action(
        &self,
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        name: String,
        glyph: Option<Icon>,
        value: Choice,
    ) -> Stateful<Div> {
        let id = id.into();
        let mut button = kit::button(id.clone(), label)
            .role(Role::Secondary)
            .size(Size::Small);
        if let Some(glyph) = glyph {
            button = button.icon(glyph);
        }
        let button = button
            .disabled(self.inert(&value))
            .build(theme())
            .max_w_full();
        self.bind(button, &id, name, value, ControlState::button())
    }

    /// Refresh beside the message that asks for it.
    fn refresh(&self, id: &'static str) -> Stateful<Div> {
        let label = self.tr("Refresh", "Обновить");
        self.small_action(
            id,
            label,
            label.to_owned(),
            Some(Icon::Refresh),
            Choice::Refresh,
        )
    }

    /// Refresh at the end of a list's name. Settings has a node of its own
    /// for it.
    fn refresh_icon(&self) -> Stateful<Div> {
        let ModelControlOrigin::Settings(window) = self.origin else {
            let label = self.tr("Refresh", "Обновить");
            return self.icon_action("refresh-sources", Icon::Refresh, label, Choice::Refresh);
        };
        let label = self.tr("Refresh sources", "Обновить источники");
        let theme = theme();
        let action = SettingsControl::RefreshSpeechSources(window);
        let send = self.send.clone();
        kit::icon_button("settings-refresh-sources", Icon::Refresh)
            .size(Size::Small)
            .build(theme)
            .relative()
            .tooltip(kit::tooltip(theme, label))
            .on_click(move |press, _, _| {
                if meant(press) {
                    let _ = send.send(Message::Settings(action));
                }
            })
            .when_some(self.accessibility, |button, frame| {
                button.child(frame.settings_marker(
                    Target::SettingsRefreshSpeechSources,
                    label,
                    Some(action),
                ))
            })
    }

    /// The close button of a message.
    pub(super) fn dismiss(
        &self,
        id: &'static str,
        label: &'static str,
        value: Choice,
    ) -> Stateful<Div> {
        self.icon_action(id, Icon::Close, label, value)
    }

    /// A quiet icon with its name in the tooltip.
    fn icon_action(
        &self,
        id: &'static str,
        glyph: Icon,
        label: &'static str,
        value: Choice,
    ) -> Stateful<Div> {
        let id = SharedString::from(id);
        let theme = theme();
        let button = kit::icon_button(id.clone(), glyph)
            .size(Size::Small)
            .disabled(self.inert(&value))
            .build(theme)
            .tooltip(kit::tooltip(theme, label));
        self.bind(button, &id, label.into(), value, ControlState::button())
    }

    /// One option of a segmented control that sends a choice.
    pub(super) fn segment(
        &self,
        id: impl Into<SharedString>,
        label: &'static str,
        value: Choice,
    ) -> Stateful<Div> {
        let id = id.into();
        let (_, selected) = self.describe(&value);
        let name = self.spoken(&value, label);
        let inert = self.inert(&value);
        self.bind(
            kit::segment_state(theme(), id.clone(), label, selected, inert),
            &id,
            name,
            value,
            ControlState::radio(selected),
        )
    }
}

/// The lists the Settings page on sound and transcription shares with setup,
/// for it to put in cards of its own.
pub(crate) struct SoundAndSpeech {
    /// The models on this Mac. None while a cloud service writes the
    /// transcript.
    pub(crate) models: Option<Div>,
    pub(crate) sources: Div,
}

pub(crate) fn sound_and_speech_options(
    prep: &Preparation,
    view: &PanelView,
    id: WindowId,
    accessibility: Option<&AccessibilityFrame>,
) -> SoundAndSpeech {
    let choices = ChoiceList {
        prep,
        origin: ModelControlOrigin::Settings(id),
        accessibility,
        send: &view.send,
        held: false,
    };
    let local = view.cloud_speech.saved.is_none();
    SoundAndSpeech {
        models: local.then(|| local_speech_options(&choices, view)),
        sources: choices.audio_options().flow(),
    }
}

impl ChoiceList<'_> {
    /// Microphone and meeting audio side by side, stacked when narrow.
    pub(super) fn audio_options(&self) -> Sides {
        Sides {
            lists: [microphone_options(self), system_options(self)],
            least: 220.,
        }
    }
}

/// The model choice's save progress or problem. `in_settings` picks the
/// recovery copy for the Settings window, which cannot reread settings.
pub(super) fn selection_status(prep: &Preparation, in_settings: bool) -> Option<String> {
    let language = prep.choices.interface_language;
    let tr = |english, russian| text(language, english, russian);
    match prep.local_speech_status {
        LocalSpeechStatus::Idle => None,
        LocalSpeechStatus::Saving(_) => {
            Some(tr("Saving the model choice…", "Сохраняем выбор модели…").into())
        }
        LocalSpeechStatus::Rejected => Some(
            tr(
                "Couldn't save that choice. Your previous model is still selected.",
                "Не удалось сохранить выбор. Осталась прежняя модель.",
            )
            .into(),
        ),
        LocalSpeechStatus::Reload => Some(crate::view::reload_copy(in_settings, language).into()),
    }
}

/// A download or disk size in decimal units, as Finder shows it.
pub(super) fn size_label(bytes: u64, language: MeetingLanguage) -> String {
    let russian = language == MeetingLanguage::Russian;
    let (value, unit) = if bytes >= 1_000_000_000 {
        (
            format!("{:.1}", bytes as f64 / 1e9),
            if russian { "ГБ" } else { "GB" },
        )
    } else {
        (
            format!("{}", (bytes as f64 / 1e6).round().max(1.) as u64),
            if russian { "МБ" } else { "MB" },
        )
    };
    let value = if russian {
        value.replace('.', ",")
    } else {
        value
    };
    format!("{value} {unit}")
}

/// "42 of 148 MB", in the larger unit of the two.
fn transfer_label(done: u64, total: u64, language: MeetingLanguage) -> String {
    let russian = language == MeetingLanguage::Russian;
    let (scale, unit, digits) = if total >= 1_000_000_000 {
        (1e9, if russian { "ГБ" } else { "GB" }, 1)
    } else {
        (1e6, if russian { "МБ" } else { "MB" }, 0)
    };
    let number = |bytes: u64| {
        let value = format!("{:.*}", digits, bytes as f64 / scale);
        if russian {
            value.replace('.', ",")
        } else {
            value
        }
    };
    let of = if russian { "из" } else { "of" };
    format!("{} {of} {} {unit}", number(done.min(total)), number(total))
}

fn remaining_label(left: Duration, language: MeetingLanguage) -> String {
    let minutes = left.as_secs().div_ceil(60);
    match (minutes, language) {
        (0 | 1, MeetingLanguage::English) => "under 1 min left".into(),
        (0 | 1, MeetingLanguage::Russian) => "меньше минуты".into(),
        (minutes, MeetingLanguage::English) => format!("about {minutes} min left"),
        (minutes, MeetingLanguage::Russian) => format!("около {minutes} мин"),
    }
}

fn precision_label(precision: WhisperPrecision, language: MeetingLanguage) -> &'static str {
    match precision {
        WhisperPrecision::Original => text(language, "full size", "полная"),
        WhisperPrecision::Q8Zero => text(language, "balanced", "сбалансированная"),
        WhisperPrecision::Q5Zero | WhisperPrecision::Q5One => {
            text(language, "compact", "компактная")
        }
    }
}

/// What a Whisper variant is for, then its name, size and need. Several
/// variants of a model are for the same thing, so with `show_precision` the
/// name leads. The size is left out while the model's status names it.
fn whisper_copy(
    variant: &WhisperModel,
    show_precision: bool,
    show_size: bool,
    language: MeetingLanguage,
) -> (String, String) {
    let tr = |english, russian| text(language, english, russian);
    let purpose = match variant.profile {
        WhisperProfile::Base => tr(
            "About 100 languages, quickest",
            "Около 100 языков, быстрее всех",
        ),
        WhisperProfile::Small => tr(
            "About 100 languages, balanced",
            "Около 100 языков, золотая середина",
        ),
        WhisperProfile::Medium => tr(
            "About 100 languages, more accurate and slower",
            "Около 100 языков, точнее и медленнее",
        ),
        WhisperProfile::LargeV3Turbo => tr(
            "About 100 languages, most accurate",
            "Около 100 языков, точнее всех",
        ),
    };
    let name = freely_desktop::onboarding::whisper_name(&variant.manifest().id);
    let (title, mut detail) = if show_precision {
        let precision = precision_label(variant.precision, language);
        (format!("{name}, {precision}"), purpose.to_owned())
    } else {
        (purpose.to_owned(), name.to_owned())
    };
    if show_size {
        let size = size_label(variant.manifest().bytes, language);
        detail = format!("{detail} · {size}");
    }
    let memory = variant.memory_budget_mib.div_ceil(1024);
    let detail = format!(
        "{detail} · {}",
        match language {
            MeetingLanguage::English => format!("up to {memory} GB of memory"),
            MeetingLanguage::Russian => format!("до {memory} ГБ памяти"),
        },
    );
    (title, detail)
}

/// The family name of the selected model on this Mac.
pub(super) fn local_model_name(prep: &Preparation) -> &str {
    match &prep.local_speech {
        DesktopLocalSpeechModel::Parakeet => "Parakeet",
        DesktopLocalSpeechModel::Whisper { model_id } => {
            freely_desktop::onboarding::whisper_name(model_id)
        }
    }
}

/// What Parakeet v3 understands. It hears by itself which language is spoken.
pub(super) fn parakeet_languages(language: MeetingLanguage) -> &'static str {
    text(
        language,
        "detects 25 European languages, Russian included",
        "определяет 25 европейских языков, включая русский",
    )
}

/// The models that run on this Mac: what each is for in plain words, then
/// its name and size. The selected one shows its download.
pub(super) fn local_speech_options(list: &ChoiceList<'_>, view: &PanelView) -> Div {
    let prep = list.prep;
    let language = prep.choices.interface_language;
    let tr = |english, russian| text(language, english, russian);
    let in_settings = matches!(list.origin, ModelControlOrigin::Settings(_));
    let installed = |selection: &DesktopLocalSpeechModel| {
        prep.local_models.installed.contains(selection)
            || (*selection == prep.local_speech
                && prep
                    .model
                    .as_ref()
                    .is_some_and(|model| matches!(model.state, ModelState::Ready)))
    };
    let downloaded = |selection: &DesktopLocalSpeechModel, detail: String| {
        if installed(selection) {
            format!("{detail} · {}", tr("downloaded", "загружена"))
        } else {
            detail
        }
    };
    let status = |selection: &DesktopLocalSpeechModel| {
        (*selection == prep.local_speech)
            .then(|| selected_model_status(list, view))
            .flatten()
    };
    let size_in_status = |selection: &DesktopLocalSpeechModel| {
        *selection == prep.local_speech && status_names_size(prep)
    };
    // The question stands under the row that raised it, where the person is
    // looking and its buttons are in reach.
    let question = |selection: &DesktopLocalSpeechModel| {
        prep.pending_switch()
            .filter(|pending| *pending == selection)
            .map(|pending| {
                shown_once(prep, switch_confirmation(list, pending.clone())).my(px(space::XS))
            })
    };
    let parakeet = DesktopLocalSpeechModel::Parakeet;
    let parakeet_size = prep.local_models.parakeet_bytes.or_else(|| {
        prep.model
            .as_ref()
            .filter(|_| prep.local_speech == parakeet)
            .and_then(|model| model.info.as_ref())
            .map(|info| info.total_bytes)
    });
    let mut parakeet_detail = format!(
        "{} · Parakeet · {}",
        tr("Recommended", "Рекомендуется"),
        parakeet_languages(language)
    );
    if let Some(bytes) = parakeet_size.filter(|_| !size_in_status(&parakeet)) {
        parakeet_detail = format!("{parakeet_detail} · {}", size_label(bytes, language));
    }
    let choices = if in_settings {
        list_rows().child(list_name(
            tr("Speech model", "Модель речи"),
            Icon::Waveform,
            None,
        ))
    } else {
        // As far apart as the rows of any other list of choices.
        page::choices().mx_0()
    }
    .child(list.row_with(
        "local-speech-parakeet",
        tr("Fast and accurate", "Быстрая и точная"),
        Some(downloaded(&parakeet, parakeet_detail).into()),
        status(&parakeet),
        Choice::Model(parakeet.clone()),
    ))
    .children(question(&parakeet));
    let choices = with_model_status(choices, list, view);
    if !WHISPER_ENGINE_LINKED {
        return if prep.local_speech == DesktopLocalSpeechModel::Parakeet {
            choices.child(inset(page::sentence(tr(
                "Whisper is unavailable in this build.",
                "Whisper недоступен в этой сборке.",
            ))))
        } else {
            // The chosen model has no row to say it.
            choices.children(selected_model_status(list, view).map(|(status, _)| inset(status)))
        };
    }
    let Ok(variants) = whisper_models() else {
        return choices.child(inset(page::status(
            Tone::Warning,
            tr(
                "The bundled Whisper list could not be read. Reinstall Freely to use Whisper.",
                "Не удалось прочитать список моделей Whisper. Переустановите Freely, чтобы пользоваться Whisper.",
            ),
        )));
    };
    let show_all = prep.all_whisper_variants;
    choices
        .children(variants.iter().enumerate().flat_map(|(index, variant)| {
            let manifest = variant.manifest();
            let selection = DesktopLocalSpeechModel::Whisper {
                model_id: manifest.id.clone(),
            };
            let recommended =
                variant.is_fast_recommendation() || variant.is_quality_recommendation();
            let asked = question(&selection);
            if !show_all && !recommended && asked.is_none() && selection != prep.local_speech {
                return Vec::new();
            }
            let (title, detail) = whisper_copy(
                variant,
                show_all || !recommended,
                !size_in_status(&selection),
                language,
            );
            let row = list.row_with(
                format!("local-speech-variant-{index}"),
                title,
                Some(downloaded(&selection, detail).into()),
                status(&selection),
                Choice::Model(selection),
            );
            std::iter::once(row.into_any_element())
                .chain(asked.map(IntoElement::into_any_element))
                .collect()
        }))
        .child(list.disclosure(
            "toggle-whisper-variants",
            if show_all {
                tr("Show fewer variants", "Показать меньше вариантов")
            } else {
                tr("Show all variants", "Показать все варианты")
            },
            Choice::ToggleAllModels,
        ))
}

/// What a press on a model brought up. The page moves to it once, or the
/// press would seem to do nothing where it stands under the edge.
fn shown_once(prep: &Preparation, note: impl IntoElement) -> Div {
    let new = prep.show_model_note.clone();
    div()
        .flex()
        .flex_col()
        .on_children_prepainted(move |note, window, _| {
            if new.take() {
                page::show_here(note, window);
            }
        })
        .child(note)
}

/// Text under a list of rows, in line with the rows' marks.
fn inset(copy: Div) -> Div {
    copy.mx(px(ROW_REACH)).my(px(space::XS))
}

/// How the selected model's download is going, with the one thing to do
/// about it. A model that is ready needs no words.
/// How the chosen model is doing, inside its row, and whether that is more
/// than what VoiceOver hears.
fn selected_model_status(list: &ChoiceList<'_>, view: &PanelView) -> Option<(Div, bool)> {
    let prep = list.prep;
    let language = prep.choices.interface_language;
    let model = prep.model.as_ref()?;
    let ready = matches!(model.state, ModelState::Ready);
    let action = model_action_button(
        view,
        list.origin,
        list.accessibility,
        language,
        ActionSize::Small,
    );
    let status = div()
        .relative()
        .children(model_marker(model, language, list.accessibility))
        .when(!ready, |status| {
            status
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(space::M))
                .pt(px(space::S))
                .pb(px(space::XS))
                .child(page::side(160., model_progress(model, language)))
                .children(action.map(page::whole))
        });
    Some((status, !ready))
}

/// Saving status and a pending switch sit with the list they belong to.
fn with_model_status(choices: Div, list: &ChoiceList<'_>, view: &PanelView) -> Div {
    let prep = list.prep;
    choices.when_some(
        selection_status(prep, view.settings.is_some()),
        |body, status| match prep.local_speech_status {
            LocalSpeechStatus::Saving(_) => {
                body.child(inset(page::working("speech-model-saving", status)))
            }
            LocalSpeechStatus::Reload => body.child(inset(shown_once(
                prep,
                view.reload_line(
                    "speech-model",
                    Tone::Warning,
                    status,
                    prep.choices.interface_language,
                    list.accessibility,
                ),
            ))),
            _ => body.child(inset(shown_once(prep, page::status(Tone::Warning, status)))),
        },
    )
}

/// Choosing another model while one downloads stops that download.
fn switch_confirmation(list: &ChoiceList<'_>, pending: DesktopLocalSpeechModel) -> Div {
    let language = list.prep.choices.interface_language;
    let tr = |english, russian| text(language, english, russian);
    kit::banner(
        Tone::Warning,
        tr("Stop the current download?", "Остановить текущую загрузку?"),
    )
    .body(tr(
        "Switching models stops the download in progress. You can resume it later.",
        "При смене модели текущая загрузка остановится. Её можно будет продолжить позже.",
    ))
    .action(list.action(
        "confirm-model-switch",
        tr("Switch model", "Сменить модель"),
        Role::Secondary,
        None,
        Choice::ConfirmModel(pending),
    ))
    .action(list.action(
        "keep-model-download",
        tr("Keep downloading", "Продолжить загрузку"),
        Role::Quiet,
        None,
        Choice::KeepModel,
    ))
    .build(theme())
}

/// Visible model status. Download progress shows the transfer and an
/// estimate; VoiceOver hears [`model_announcement`] instead.
pub(super) fn model_status(model: &ModelPreparation, language: MeetingLanguage) -> String {
    let tr = |english, russian| text(language, english, russian);
    match &model.state {
        ModelState::Progress(progress) if progress.total_bytes > 0 => {
            if is_download(&progress.phase) {
                let mut status = format!(
                    "{} · {}",
                    tr("Downloading", "Загрузка"),
                    transfer_label(progress.completed_bytes, progress.total_bytes, language)
                );
                if let Some(left) = model.remaining() {
                    status = format!("{status} · {}", remaining_label(left, language));
                }
                status
            } else {
                model_announcement(model, language)
            }
        }
        _ => model_announcement(model, language),
    }
}

/// Whether the selected model's status already says how large it is.
pub(super) fn status_names_size(prep: &Preparation) -> bool {
    prep.model.as_ref().is_some_and(|model| {
        model.info.is_some() && matches!(model.state, ModelState::Missing | ModelState::Progress(_))
    })
}

fn is_download(phase: &str) -> bool {
    phase == "Downloading model"
}

/// The status VoiceOver announces. Progress moves in 10% steps so a long
/// download does not interrupt every few hundred milliseconds.
pub(super) fn model_announcement(model: &ModelPreparation, language: MeetingLanguage) -> String {
    let tr = |english, russian| text(language, english, russian);
    let size = model
        .info
        .as_ref()
        .map(|info| size_label(info.total_bytes, language));
    match &model.state {
        ModelState::Checking => tr("Checking the speech model…", "Проверяем модель речи…").into(),
        ModelState::Missing => match (size, language) {
            (Some(size), MeetingLanguage::English) => format!("{size} to download once · free"),
            (Some(size), MeetingLanguage::Russian) => {
                format!("Загрузить {size} один раз · бесплатно")
            }
            (None, _) => tr("Downloaded once · free", "Загружается один раз · бесплатно").into(),
        },
        ModelState::Downloading => tr("Preparing the download…", "Готовим загрузку…").into(),
        ModelState::Progress(progress) => {
            let phase = match progress.phase.as_str() {
                "Downloading model" => tr("Downloading", "Загрузка"),
                "Verifying model" => tr("Verifying", "Проверка"),
                _ => tr("Preparing", "Подготовка"),
            };
            let step = (progress.fraction().clamp(0., 1.) * 10.).floor() * 10.;
            format!("{phase} · {step:.0}%")
        }
        ModelState::Cancelling => tr("Stopping the download…", "Останавливаем загрузку…").into(),
        ModelState::Cancelled => tr(
            "Download stopped. Choose Resume download to continue.",
            "Загрузка остановлена. Чтобы продолжить, нажмите «Продолжить загрузку».",
        )
        .into(),
        ModelState::Ready => tr("Ready · works offline", "Готово · работает без интернета").into(),
        ModelState::Failed(error) => model_error(error, language),
        ModelState::EngineUnavailable => tr(
            "This speech model isn't available in this version of Freely. Choose another model.",
            "Эта модель речи недоступна в этой версии Freely. Выберите другую модель.",
        )
        .into(),
        ModelState::Unavailable => tr(
            "The saved speech model can't be found. Choose another model or reinstall Freely.",
            "Сохранённая модель речи не найдена. Выберите другую модель или переустановите Freely.",
        )
        .into(),
    }
}

/// The tone and progress bar that go with a model state.
pub(super) fn model_tone(model: &ModelPreparation) -> Tone {
    match &model.state {
        ModelState::Ready => Tone::Success,
        ModelState::Failed(_) | ModelState::EngineUnavailable | ModelState::Unavailable => {
            Tone::Danger
        }
        // A first download is a step, not a fault, and a stopped one was
        // stopped by the user.
        _ => Tone::Neutral,
    }
}

/// The visible model status with its progress bar or spinner.
pub(super) fn model_progress(model: &ModelPreparation, language: MeetingLanguage) -> Div {
    let theme = theme();
    let status = model_status(model, language);
    let busy = matches!(
        &model.state,
        ModelState::Checking | ModelState::Downloading | ModelState::Cancelling
    ) || matches!(&model.state, ModelState::Progress(progress) if progress.total_bytes == 0);
    let fraction = match &model.state {
        ModelState::Progress(progress) if progress.total_bytes > 0 => {
            Some(progress.fraction() as f32)
        }
        _ => None,
    };
    page::stack()
        .gap(px(space::S))
        .child(match fraction {
            _ if busy => page::working_note("model-activity", status),
            Some(_) => page::note(Icon::Download, status),
            None => page::status(model_tone(model), status),
        })
        .children(fraction.map(|share| page::whole(kit::progress(theme, share))))
}

/// The label of a model action. Error copy names these exact buttons.
pub(super) fn model_action_label(action: ModelAction, language: MeetingLanguage) -> &'static str {
    let tr = |english, russian| text(language, english, russian);
    match action {
        ModelAction::Download => tr("Download model", "Загрузить модель"),
        ModelAction::Repair => tr("Retry download", "Повторить загрузку"),
        ModelAction::Resume => tr("Resume download", "Продолжить загрузку"),
        ModelAction::Cancel => tr("Cancel download", "Отменить загрузку"),
    }
}

/// Where a model action stands: the page's one primary, a button of its own,
/// or a small one inside a row.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ActionSize {
    Primary,
    Regular,
    Small,
}

/// The model action as a button. Cancel is never the primary, and a button
/// inside a row keeps the row from reacting to its press.
pub(super) fn model_action_button(
    view: &PanelView,
    origin: ModelControlOrigin,
    accessibility: Option<&AccessibilityFrame>,
    language: MeetingLanguage,
    size: ActionSize,
) -> Option<Stateful<Div>> {
    let control = view.model_control(origin)?;
    let label = model_action_label(control.action, language);
    let primary = size == ActionSize::Primary && control.action != ModelAction::Cancel;
    let glyph = match control.action {
        ModelAction::Download | ModelAction::Resume => Some(Icon::Download),
        ModelAction::Repair => Some(Icon::Retry),
        ModelAction::Cancel => None,
    };
    let mut button = kit::button("local-model-action", label)
        .role(if primary {
            Role::Primary
        } else {
            Role::Secondary
        })
        .size(match size {
            ActionSize::Primary => Size::Large,
            ActionSize::Regular => Size::Regular,
            ActionSize::Small => Size::Small,
        });
    if let Some(glyph) = glyph {
        button = button.icon(glyph);
    }
    let send = view.send.clone();
    Some(
        button
            .build(theme())
            .max_w_full()
            .relative()
            .when(size != ActionSize::Small, |button| {
                button.flex_shrink().py(px(space::XS))
            })
            .when(size == ActionSize::Small, |button| button.occlude())
            .on_click(move |press, _, _| {
                if meant(press) {
                    let _ = send.send(Message::ModelControl(control));
                }
            })
            .when_some(accessibility, |button, frame| {
                button.child(frame.model_control_marker(label, control))
            }),
    )
}

/// The speech model's status marker for VoiceOver.
pub(super) fn model_marker(
    model: &ModelPreparation,
    language: MeetingLanguage,
    accessibility: Option<&AccessibilityFrame>,
) -> Option<impl IntoElement> {
    let announcement = model_announcement(model, language);
    accessibility.map(|frame| {
        frame.marker(
            Target::LocalSpeechModelStatus,
            announcement.clone(),
            Some(announcement),
        )
    })
}

/// Every installer failure as what happened and the one thing to do next.
/// Button names match [`model_action_label`].
pub(super) fn model_error(error: &ModelInstallError, language: MeetingLanguage) -> String {
    let russian = language == MeetingLanguage::Russian;
    let pick = |english: &str, russian_text: &str| {
        if russian {
            russian_text.to_owned()
        } else {
            english.to_owned()
        }
    };
    match error {
        ModelInstallError::InvalidManifest => pick(
            "This copy of Freely has a damaged model list. Reinstall Freely, then try again.",
            "Список моделей в этой копии Freely повреждён. Переустановите Freely и попробуйте снова.",
        ),
        ModelInstallError::InsufficientSpace { required } => {
            let size = size_label(*required, language);
            if russian {
                format!("Недостаточно места на диске. Освободите {size} и нажмите «Повторить загрузку».")
            } else {
                format!("Not enough disk space. Free up {size}, then choose Retry download.")
            }
        }
        ModelInstallError::DownloadFailed => pick(
            "The download didn't finish. Check your internet connection, then choose Retry download.",
            "Загрузка не завершилась. Проверьте интернет и нажмите «Повторить загрузку».",
        ),
        ModelInstallError::SizeMismatch => pick(
            "The downloaded file has an unexpected size. Choose Retry download.",
            "Размер загруженного файла не совпадает. Нажмите «Повторить загрузку».",
        ),
        ModelInstallError::ChecksumMismatch => pick(
            "The model files are damaged. Choose Retry download to repair them.",
            "Файлы модели повреждены. Нажмите «Повторить загрузку», чтобы восстановить их.",
        ),
        ModelInstallError::NotInstalled => pick(
            "The speech model isn't downloaded yet. Choose Download model.",
            "Модель речи ещё не загружена. Нажмите «Загрузить модель».",
        ),
        ModelInstallError::Busy => pick(
            "This model is already downloading in another Freely window. Wait for it to finish.",
            "Эта модель уже загружается в другом окне Freely. Дождитесь окончания.",
        ),
        ModelInstallError::PublicationFailed => pick(
            "Freely couldn't save the model. Check that your disk has free space, then choose Retry download.",
            "Не удалось сохранить модель. Проверьте место на диске и нажмите «Повторить загрузку».",
        ),
        ModelInstallError::UnsafeFile => pick(
            "The model folder contains an unexpected file. Choose Retry download. If it fails again, reinstall Freely.",
            "В папке модели есть лишний файл. Нажмите «Повторить загрузку». Если не поможет, переустановите Freely.",
        ),
        ModelInstallError::StorageUnavailable => pick(
            "Freely can't open its model folder. Check disk space and permissions, then choose Retry download.",
            "Freely не может открыть папку моделей. Проверьте место на диске и права доступа и нажмите «Повторить загрузку».",
        ),
        ModelInstallError::Cancelled => pick(
            "Download stopped. Choose Resume download to continue.",
            "Загрузка остановлена. Чтобы продолжить, нажмите «Продолжить загрузку».",
        ),
    }
}

/// The same words for a Prepare row, where the retry button stands beside
/// them and need not be named.
pub(super) fn row_error(error: &ModelInstallError, language: MeetingLanguage) -> String {
    let copy = model_error(error, language);
    for (ending, end) in [
        (", then choose Retry download.", "."),
        (" Choose Retry download.", ""),
        (" и нажмите «Повторить загрузку».", "."),
        (" Нажмите «Повторить загрузку».", ""),
    ] {
        if let Some(words) = copy.strip_suffix(ending) {
            return format!("{words}{end}");
        }
    }
    copy
}

/// The speech language for the next meeting, where the transcription has to
/// be told it. Settings keeps its own control; this one drafts the same
/// value from the setup pages.
pub(super) fn speech_language(list: &ChoiceList<'_>, view: &PanelView) -> Option<Div> {
    let prep = list.prep;
    if !view.asks_speech_language(prep) {
        return None;
    }
    let language = prep.choices.interface_language;
    let theme = theme();
    let segment = |choice: WhisperLanguage, id: &'static str| {
        list.segment(
            id,
            whisper_language::short_label(choice, language),
            Choice::SpeechLanguage(choice),
        )
    };
    Some(
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(space::M))
            .child(page::whole(kit::eyebrow(
                theme,
                text(language, "Speech language", "Язык речи"),
            )))
            .child(page::whole(
                kit::segmented(theme)
                    .child(segment(WhisperLanguage::Auto, "setup-speech-language-auto"))
                    .child(segment(
                        WhisperLanguage::English,
                        "setup-speech-language-english",
                    ))
                    .child(segment(
                        WhisperLanguage::Russian,
                        "setup-speech-language-russian",
                    )),
            ))
            .when_some(
                prep.next_whisper_language
                    .status(language, view.settings.is_some()),
                |row, status| row.child(page::sentence(status)),
            )
            .when(prep.next_whisper_language.needs_reload(), |row| {
                row.children(
                    view.reload_button("speech-language", language, list.accessibility)
                        .map(page::whole),
                )
            }),
    )
}

/// Your side of the call: the default input, Off, then every connected one.
fn microphone_options(list: &ChoiceList<'_>) -> Named {
    let prep = list.prep;
    let tr = |english, russian| list.tr(english, russian);
    let inventory = &prep.inventory;
    let rows = list_rows()
        .when(
            prep.microphone_missing() || inventory.no_microphone(),
            |column| {
                let (tone, copy) = if prep.microphone_missing() {
                    (Tone::Warning, missing_microphone(prep))
                } else {
                    (
                        Tone::Neutral,
                        tr(
                            "No microphone found. Connect one, then refresh.",
                            "Микрофон не найден. Подключите его и обновите список.",
                        ),
                    )
                };
                column.child(inset(trouble(
                    tone,
                    copy,
                    Some(list.refresh("refresh-microphones").into_any_element()),
                )))
            },
        )
        .when(inventory.default_microphone, |column| {
            column.child(list.row(
                "microphone-default",
                tr("System default", "Системный по умолчанию"),
                inventory.default_name.as_ref().map(|name| {
                    match prep.choices.interface_language {
                        MeetingLanguage::English => format!("Now {name}"),
                        MeetingLanguage::Russian => format!("Сейчас это {name}"),
                    }
                    .into()
                }),
                Choice::Microphone(MeetingMicrophone::SystemDefault),
            ))
        })
        .child(list.button(
            "microphone-off",
            tr("Off", "Выкл."),
            Choice::Microphone(MeetingMicrophone::Off),
        ))
        .children(
            inventory
                .microphones
                .iter()
                .enumerate()
                .map(|(index, microphone)| {
                    list.button(
                        format!("microphone-device-{index}"),
                        inventory.microphone_name(&microphone.id),
                        Choice::Microphone(MeetingMicrophone::Device {
                            uid: microphone.id.clone(),
                        }),
                    )
                }),
        );
    let title = tr("Microphone (You)", "Микрофон (Вы)");
    named(title, Icon::You, None, rows)
}

/// Why the chosen microphone cannot be heard.
pub(super) fn missing_microphone(prep: &Preparation) -> &'static str {
    let tr = |english, russian| text(prep.choices.interface_language, english, russian);
    if prep.choices.microphone == MeetingMicrophone::SystemDefault {
        tr(
            "No microphone is connected",
            "Ни один микрофон не подключён",
        )
    } else {
        tr(
            "Your microphone isn't connected",
            "Ваш микрофон не подключён",
        )
    }
}

/// Why the chosen app cannot be heard.
pub(super) fn missing_app(prep: &Preparation) -> String {
    let MeetingSystemAudio::Application { bundle_id } = &prep.choices.system_audio else {
        return String::new();
    };
    let app = prep.inventory.app_name(bundle_id);
    match prep.choices.interface_language {
        MeetingLanguage::English => format!("{app} isn't open"),
        MeetingLanguage::Russian => format!("{app} не открыт"),
    }
}

/// Apps shown before More apps, the chosen one among them, so the list still
/// ends with Off on screen. One app too many is shown rather than folded.
const FIRST_APPS: usize = 3;

/// Which apps are listed at once: the first ones, which are the ones people
/// call in, and always the chosen one.
fn apps_shown(count: usize, chosen: Option<usize>, more: bool) -> Vec<bool> {
    if more || count <= FIRST_APPS + 1 {
        return vec![true; count];
    }
    // A chosen app from further down takes the place of the last first one.
    let first = match chosen {
        Some(chosen) if chosen >= FIRST_APPS => FIRST_APPS - 1,
        _ => FIRST_APPS,
    };
    (0..count)
        .map(|index| index < first || chosen == Some(index))
        .collect()
}

/// The other side of the call: the open apps, then everything the Mac plays.
fn system_options(list: &ChoiceList<'_>) -> Named {
    let prep = list.prep;
    let tr = |english, russian| list.tr(english, russian);
    let apps = &prep.inventory.applications;
    let browser = tr(
        "May include sound from its other tabs",
        "Может захватить звук других вкладок",
    );
    let chosen = apps.iter().position(|app| {
        matches!(&prep.choices.system_audio,
            MeetingSystemAudio::Application { bundle_id } if *bundle_id == app.bundle_id)
    });
    let shown = apps_shown(apps.len(), chosen, prep.more_apps);
    let folded = shown.iter().filter(|shown| !**shown).count();
    // A message in this column brings a button that refreshes.
    let message = prep.meeting_app_missing() || apps.is_empty();
    let refresh = (!message).then(|| list.refresh_icon());
    let reset = prep.offers_all_system_audio();
    let all_detail = if reset {
        tr(
            "Turned off after your last meeting. Choose it again for this one.",
            "Выключен после прошлой встречи. Для этой выберите его снова.",
        )
    } else {
        tr(
            "Everything this Mac plays, including notifications",
            "Любой звук Mac, включая уведомления",
        )
    };
    let all = tr("All system audio", "Весь системный звук");
    let rows = list_rows()
        .when(prep.meeting_app_missing(), |column| {
            column.child(inset(trouble(
                Tone::Warning,
                missing_app(prep),
                Some(list.refresh("refresh-applications").into_any_element()),
            )))
        })
        .when(apps.is_empty() && !prep.meeting_app_missing(), |column| {
            column.child(inset(trouble(
                Tone::Neutral,
                tr(
                    "No meeting app is open. Open yours, then refresh.",
                    "Приложение для встреч не открыто. Откройте его и обновите список.",
                ),
                Some(list.refresh("refresh-applications").into_any_element()),
            )))
        })
        .children(
            apps.iter()
                .enumerate()
                .filter(|(index, _)| shown[*index])
                .map(|(index, app)| {
                    let detail = known_app(&app.bundle_id, &app.name)
                        .filter(|(_, kind)| *kind == AppKind::Browser)
                        .map(|_| SharedString::from(browser));
                    list.row(
                        format!("meeting-audio-app-{index}"),
                        prep.inventory.app_label(app),
                        detail,
                        Choice::SystemAudio(MeetingSystemAudio::Application {
                            bundle_id: app.bundle_id.clone(),
                        }),
                    )
                }),
        )
        // The app for the call may simply not be running yet.
        .when(
            !message && prep.hears_only_you() && prep.inventory.call_apps().next().is_none(),
            |column| {
                column.child(inset(page::sentence(tr(
                    "Call app not here? Open it, then refresh.",
                    "Нет в списке? Откройте его и обновите.",
                ))))
            },
        )
        .when(folded > 0 || prep.more_apps, |column| {
            column.child(list.disclosure(
                "toggle-more-apps",
                if prep.more_apps {
                    tr("Fewer apps", "Меньше приложений").to_owned()
                } else {
                    format!("{} ({folded})", tr("More apps", "Другие приложения"))
                },
                Choice::ToggleMoreApps,
            ))
        })
        .child(
            list.row(
                "all-system-audio",
                all,
                Some(all_detail.into()),
                Choice::SystemAudio(MeetingSystemAudio::AllSystemAudio),
            )
            .when_some(
                list.accessibility
                    .filter(|_| reset && list.origin == ModelControlOrigin::Preparation),
                |row, frame| {
                    row.child(frame.marker(
                        Target::BroadAudioNotice,
                        all.to_owned(),
                        Some(format!("{all}. {all_detail}")),
                    ))
                },
            ),
        )
        .child(list.button(
            "meeting-audio-off",
            tr("Off", "Выкл."),
            Choice::SystemAudio(MeetingSystemAudio::Off),
        ));
    let title = tr("Meeting audio (Others)", "Звук встречи (Собеседники)");
    named(title, Icon::Others, refresh, rows)
}

/// The rows of a list with a name.
fn list_rows() -> Div {
    page::stack().gap(px(space::XXS))
}

/// A list of rows with its name.
fn named(title: &'static str, glyph: Icon, end: Option<Stateful<Div>>, rows: Div) -> Named {
    Named {
        name: list_name(title, glyph, end).into_any_element(),
        rows,
    }
}

/// The name of a list, with the control for the whole list at its end.
fn list_name(title: &'static str, glyph: Icon, end: Option<Stateful<Div>>) -> Adaptive {
    let theme = theme();
    page::adaptive(move |room, _| {
        // Two columns in a small panel leave a name just enough for one
        // line, so it stands without its icon.
        let small = (460. ..620.).contains(&room.width);
        let glyph =
            (!small).then(|| icon_sized(glyph, rems(1.)).text_color(rgb(theme.palette.accent)));
        page::heading(
            div()
                .flex()
                .items_center()
                // The name stands over those of the rows.
                .gap(px(space::M + 2.))
                .min_h(rems(1.875))
                .mb(px(space::XS))
                .px(px(ROW_REACH))
                .children(glyph)
                .child(kit::row_title(theme, title).flex_1().when(small, |title| {
                    title
                        .text_size(freely_desktop::theme::text::body())
                        .whitespace_nowrap()
                }))
                .children(end),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_apps_people_call_in_are_listed_at_once() {
        let shown = |count: usize, chosen: Option<usize>| {
            apps_shown(count, chosen, false)
                .into_iter()
                .enumerate()
                .filter_map(|(index, shown)| shown.then_some(index))
                .collect::<Vec<_>>()
        };
        // One more than the first few is shown, not folded behind a button.
        assert_eq!(shown(4, None), [0, 1, 2, 3]);
        assert_eq!(shown(6, None), [0, 1, 2]);
        assert_eq!(shown(6, Some(1)), [0, 1, 2]);
        // The chosen app never hides, and the list does not grow for it.
        assert_eq!(shown(6, Some(5)), [0, 1, 5]);
        assert!(apps_shown(6, None, true).into_iter().all(|shown| shown));
    }

    #[test]
    fn every_open_variant_has_a_name_of_its_own() {
        let variants = whisper_models().unwrap();
        for language in [MeetingLanguage::English, MeetingLanguage::Russian] {
            let mut names = variants
                .iter()
                .map(|variant| whisper_copy(variant, true, true, language).0)
                .collect::<Vec<_>>();
            names.sort();
            names.dedup();
            assert_eq!(names.len(), variants.len());
        }
        let compact = variants
            .iter()
            .find(|variant| variant.manifest().id == "whisper-base-q5_1")
            .unwrap();
        let (title, detail) = whisper_copy(compact, true, true, MeetingLanguage::English);
        assert_eq!(title, "Whisper Base, compact");
        assert!(detail.starts_with("About 100 languages, quickest · "));
        let (title, _) = whisper_copy(compact, false, true, MeetingLanguage::English);
        assert_eq!(title, "About 100 languages, quickest");
    }

    #[test]
    fn sizes_use_decimal_units_and_the_localized_separator() {
        use MeetingLanguage::{English, Russian};
        assert_eq!(size_label(59_707_625, English), "60 MB");
        assert_eq!(size_label(1_624_555_275, English), "1.6 GB");
        assert_eq!(size_label(1_624_555_275, Russian), "1,6 ГБ");
        assert_eq!(
            transfer_label(42_000_000, 148_000_000, English),
            "42 of 148 MB"
        );
        assert_eq!(
            transfer_label(400_000_000, 1_600_000_000, Russian),
            "0,4 из 1,6 ГБ"
        );
        assert_eq!(
            remaining_label(Duration::from_secs(170), English),
            "about 3 min left"
        );
        assert_eq!(
            remaining_label(Duration::from_secs(20), Russian),
            "меньше минуты"
        );
    }

    #[test]
    fn every_install_failure_has_bilingual_copy_with_a_real_next_step() {
        let errors = [
            ModelInstallError::InvalidManifest,
            ModelInstallError::InsufficientSpace {
                required: 2_000_000_000,
            },
            ModelInstallError::DownloadFailed,
            ModelInstallError::SizeMismatch,
            ModelInstallError::ChecksumMismatch,
            ModelInstallError::NotInstalled,
            ModelInstallError::Busy,
            ModelInstallError::PublicationFailed,
            ModelInstallError::UnsafeFile,
            ModelInstallError::StorageUnavailable,
            ModelInstallError::Cancelled,
        ];
        let actions = [
            ModelAction::Download,
            ModelAction::Repair,
            ModelAction::Resume,
            ModelAction::Cancel,
        ];
        for language in [MeetingLanguage::English, MeetingLanguage::Russian] {
            let labels: Vec<_> = actions
                .iter()
                .map(|action| model_action_label(*action, language))
                .collect();
            for error in &errors {
                let copy = model_error(error, language);
                assert_ne!(copy, error.to_string());
                assert!(!copy.contains("MiB") && !copy.contains("bytes"), "{copy}");
                let names_button = labels.iter().any(|label| copy.contains(label));
                let reinstall = copy.contains("Reinstall") || copy.contains("Переустановите");
                let wait = copy.contains("Wait") || copy.contains("Дождитесь");
                assert!(names_button || reinstall || wait, "{copy}");
                // The row has the retry button beside the words.
                let row = row_error(error, language);
                let retry = model_action_label(ModelAction::Repair, language);
                assert!(row.ends_with('.'), "{row}");
                let whole = matches!(error, ModelInstallError::UnsafeFile)
                    || matches!(error, ModelInstallError::ChecksumMismatch);
                assert!(whole || !row.contains(retry), "{row}");
            }
            let space = model_error(&errors[1], language);
            assert!(
                space.contains("2.0 GB") || space.contains("2,0 ГБ"),
                "{space}"
            );
        }
    }

    #[test]
    fn voiceover_progress_moves_in_ten_percent_steps() {
        let progress = |completed_bytes| {
            ModelPreparation::new(
                None,
                ModelState::Progress(freely_stt::ModelInstallProgress {
                    phase: "Downloading model".into(),
                    completed_bytes,
                    total_bytes: 1_000_000_000,
                }),
            )
        };
        let english = MeetingLanguage::English;
        assert_eq!(
            model_announcement(&progress(410_000_000), english),
            "Downloading · 40%"
        );
        assert_eq!(
            model_announcement(&progress(499_000_000), english),
            model_announcement(&progress(400_000_000), english)
        );
        assert_eq!(
            model_status(&progress(410_000_000), english),
            "Downloading · 0.4 of 1.0 GB"
        );
    }
}
