//! Whom Freely hears and the model on this PC that writes it down, for the
//! guide, Prepare and Settings alike. The sources are in `sources`.
mod sources;

use super::feedback;
use super::setup::parts::{card, group, inset, Kind, Press, Ui};
use super::setup::ModelProgress;
use super::speech::local_title;
use super::{page, Style};
use crate::windows_app::accessibility::{Disclosure, Frame as AccessibilityFrame, Target};
use crate::windows_app::audio_choices::Action as AudioChoice;
use crate::windows_app::{session::model_bytes, Desktop, ModelState, SetupWindow, SourceChooser};
use freely_desktop::icons::Icon;
use freely_desktop::kit::{self, Mark, Role};
use freely_desktop::local_speech::{
    whisper_models, ResolvedLocalSpeech, WhisperModel, WHISPER_ENGINE_LINKED,
};
use freely_desktop::theme::{space, text, Tone};
use freely_storage::DesktopLocalSpeechModel;
use freely_stt::whisper_models::{WhisperPrecision, WhisperProfile};
use gpui::{div, prelude::*, px, AnyElement, Context, Div, SharedString, Stateful};
use std::path::Path;
use std::sync::OnceLock;

pub(super) use sources::{
    audio_page, missing_app, missing_microphone, render_sources, search_failure, side_names,
};

/// The selected local model's display name. The guide and the preparation
/// summary use the family name; Settings shows the exact variant.
pub(super) fn model_name(desktop: &Desktop, guided: bool) -> String {
    match &desktop.settings.local_speech {
        DesktopLocalSpeechModel::Parakeet => "Parakeet".to_owned(),
        DesktopLocalSpeechModel::Whisper { model_id } if guided => {
            freely_desktop::onboarding::whisper_name(model_id).to_owned()
        }
        DesktopLocalSpeechModel::Whisper { model_id } => model_id.clone(),
    }
}

/// The chosen model on this PC is downloaded and checked, also while a
/// service writes the text.
fn local_model_ready(desktop: &Desktop) -> bool {
    desktop
        .local_model
        .is_ready_for(&desktop.settings.local_speech)
}

/// How much a model weighs, the way people compare downloads.
pub(super) fn size_label(bytes: u64, style: Style) -> String {
    let (value, unit) = if bytes >= 1_000_000_000 {
        (format!("{:.1}", bytes as f64 / 1e9), style.t("GB", "ГБ"))
    } else {
        let megabytes = (bytes as f64 / 1e6).round().max(1.) as u64;
        (megabytes.to_string(), style.t("MB", "МБ"))
    };
    let value = match style.russian() {
        true => value.replace('.', ","),
        false => value,
    };
    format!("{value} {unit}")
}

/// "248 of 671 MB", in the larger unit of the two.
pub(super) fn transfer_label(done: u64, total: u64, style: Style) -> String {
    let (scale, unit, digits) = if total >= 1_000_000_000 {
        (1e9, style.t("GB", "ГБ"), 1)
    } else {
        (1e6, style.t("MB", "МБ"), 0)
    };
    let number = |bytes: u64| {
        let value = format!("{:.digits$}", bytes as f64 / scale);
        match style.russian() {
            true => value.replace('.', ","),
            false => value,
        }
    };
    let of = style.t("of", "из");
    format!("{} {of} {} {unit}", number(done.min(total)), number(total))
}

/// What Parakeet understands. It hears by itself which language is spoken.
fn parakeet_languages(style: Style) -> &'static str {
    style.t(
        "detects 25 European languages, Russian included",
        "определяет 25 европейских языков, включая русский",
    )
}

/// What Parakeet weighs, also while another model is the chosen one.
fn parakeet_bytes() -> Option<u64> {
    static BYTES: OnceLock<Option<u64>> = OnceLock::new();
    *BYTES.get_or_init(|| {
        let model =
            ResolvedLocalSpeech::resolve_windows(&DesktopLocalSpeechModel::Parakeet, Path::new(""));
        model.ok().map(|model| model_bytes(&model).1)
    })
}

/// The one thing that moves the chosen model toward ready.
pub(super) struct ModelAction {
    pub(super) target: Target,
    pub(super) id: &'static str,
    pub(super) label: &'static str,
    pub(super) glyph: Option<Icon>,
}

impl ModelAction {
    pub(super) fn cancels(&self) -> bool {
        self.target == Target::CancelModel
    }

    fn button(&self, ui: Ui<'_>) -> Stateful<Div> {
        ui.button(
            self.id,
            self.label,
            Role::Secondary,
            self.glyph,
            self.target,
        )
        // The row around it must not react to the press as well.
        .occlude()
    }
}

/// How the chosen model on this PC is doing.
pub(super) struct ModelStatus {
    /// What stands on screen. A model that is ready needs no words.
    words: Option<String>,
    /// What UI Automation announces. A download moves there in steps of ten
    /// percent, so it does not speak several times a second.
    spoken: String,
    tone: Tone,
    working: bool,
    share: Option<f32>,
    /// The words say how large the model is.
    names_size: bool,
    pub(super) action: Option<ModelAction>,
}

impl ModelStatus {
    pub(super) fn of(desktop: &Desktop, style: Style) -> Self {
        let model = &desktop.local_model;
        let (done, total) = model.installation.as_deref().map_or((0, 0), model_bytes);
        let installable = model.installation.is_some();
        let action = |target, id, label, glyph| {
            Some(ModelAction {
                target,
                id,
                label,
                glyph,
            })
        };
        let status = |words: String, tone, action| Self {
            spoken: words.clone(),
            words: Some(words),
            tone,
            working: false,
            share: None,
            names_size: false,
            action,
        };
        let working = |words: &str| Self {
            working: true,
            ..status(words.to_owned(), Tone::Neutral, None)
        };
        let cancel = || {
            action(
                Target::CancelModel,
                "cancel-download",
                style.t("Cancel download", "Отменить загрузку"),
                None,
            )
        };
        if local_model_ready(desktop) {
            let ready = style.t("Ready · works offline", "Готово · работает без интернета");
            return Self {
                words: None,
                ..status(ready.to_owned(), Tone::Success, None)
            };
        }
        match ModelProgress::of(desktop) {
            ModelProgress::Unchecked => status(
                style.t("Not checked yet", "Ещё не проверена").to_owned(),
                Tone::Neutral,
                action(
                    Target::VerifyModel,
                    "verify-new-local-model",
                    style.t("Check the model", "Проверить модель"),
                    None,
                ),
            ),
            ModelProgress::Checking => {
                working(style.t("Checking the speech model…", "Проверяем модель речи…"))
            }
            ModelProgress::Stopping => {
                working(style.t("Stopping the download…", "Останавливаем загрузку…"))
            }
            ModelProgress::Downloading if done == 0 || total == 0 => Self {
                action: cancel(),
                ..working(style.t("Preparing the download…", "Готовим загрузку…"))
            },
            // Every byte is here, and each one is checked before it is used.
            ModelProgress::Downloading if done >= total => Self {
                action: cancel(),
                ..working(style.t("Checking the speech model…", "Проверяем модель речи…"))
            },
            ModelProgress::Downloading => {
                let words = style.t("Downloading", "Загрузка");
                let share = done as f32 / total as f32;
                let tenths = (share * 10.).floor() * 10.;
                Self {
                    spoken: format!("{words} · {tenths:.0}%"),
                    share: Some(share),
                    names_size: true,
                    ..status(
                        format!("{words} · {}", transfer_label(done, total, style)),
                        Tone::Neutral,
                        cancel(),
                    )
                }
            }
            ModelProgress::Unusable => status(
                style
                    .t(
                        "This speech model isn't available in this version of Freely. Choose another model.",
                        "Эта модель речи недоступна в этой версии Freely. Выберите другую модель.",
                    )
                    .to_owned(),
                Tone::Danger,
                None,
            ),
            ModelProgress::Missing => match &model.state {
                ModelState::Failed(error) => status(
                    feedback::describe(error, style.russian()).label(),
                    Tone::Danger,
                    installable
                        .then(|| {
                            action(
                                Target::RetryModel,
                                "retry-download",
                                style.t("Retry download", "Повторить загрузку"),
                                Some(Icon::Retry),
                            )
                        })
                        .flatten(),
                ),
                _ if done > 0 => status(
                    style
                        .t(
                            "Download stopped. Choose Resume download to continue.",
                            "Загрузка остановлена. Чтобы продолжить, нажмите «Продолжить загрузку».",
                        )
                        .to_owned(),
                    Tone::Neutral,
                    action(
                        Target::DownloadModel,
                        "download",
                        style.t("Resume download", "Продолжить загрузку"),
                        Some(Icon::Download),
                    ),
                ),
                // A first download is a step, not a fault.
                _ => Self {
                    names_size: true,
                    ..status(
                        match (total, style.russian()) {
                            (0, false) => "Downloaded once · free".to_owned(),
                            (0, true) => "Загружается один раз · бесплатно".to_owned(),
                            (_, false) => {
                                format!("{} to download once · free", size_label(total, style))
                            }
                            (_, true) => {
                                format!("Загрузить {} один раз · бесплатно", size_label(total, style))
                            }
                        },
                        Tone::Neutral,
                        action(
                            Target::DownloadModel,
                            "download",
                            style.t("Download model", "Загрузить модель"),
                            Some(Icon::Download),
                        ),
                    )
                },
            },
        }
    }

    /// The words with their progress, and the element that announces them.
    pub(super) fn draw(&self, ui: Ui<'_>) -> Div {
        let theme = ui.style.theme;
        let line = self.words.as_ref().map(|words| {
            if self.working {
                page::working_note("model-activity", words.clone())
            } else if self.share.is_some() {
                page::note(Icon::Download, words.clone())
            } else {
                page::trouble(self.tone, words.clone(), None)
            }
        });
        page::stack()
            .relative()
            .gap(px(space::S))
            .children(ui.announces(Target::ModelStatus, &self.spoken))
            .children(line)
            .children(
                self.share
                    .map(|share| page::whole(kit::progress(theme, share))),
            )
    }

    /// The same with the one thing to do about it, inside the chosen row.
    pub(super) fn in_row(&self, ui: Ui<'_>) -> Div {
        let action = self.action.as_ref().map(|action| action.button(ui));
        let shown = self.words.is_some();
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(space::M))
            .when(shown, |status| status.pt(px(space::S)).pb(px(space::XS)))
            .child(page::side(160., self.draw(ui)))
            .children(action.map(page::whole))
    }
}

/// The chosen model on this PC as one row of the guide: how its download is
/// going and the way to another one. Its action stands in the water.
pub(super) fn chosen_model(desktop: &Desktop, ui: Ui<'_>, status: &ModelStatus) -> Stateful<Div> {
    let style = ui.style;
    let mut detail = vec![model_name(desktop, true)];
    if desktop.settings.local_speech == DesktopLocalSpeechModel::Parakeet {
        detail.insert(0, ui.tr("Recommended", "Рекомендуется").to_owned());
        detail.push(parakeet_languages(style).to_owned());
    }
    let size = desktop.local_model.installation.as_deref().map(model_bytes);
    detail.extend(
        size.filter(|(_, total)| *total > 0 && !status.names_size)
            .map(|(_, total)| size_label(total, style)),
    );
    detail.push(ui.tr("works offline", "работает без интернета").to_owned());
    let detail = detail.join(" · ");
    let title = local_title(style);
    let spoken = format!("{title} · {detail}");
    let shown = status.words.is_some();
    let words = page::row_text(title, Some(detail.into())).child(
        page::stack()
            .when(shown, |more| more.pt(px(space::S)).pb(px(space::XS)))
            .child(status.draw(ui)),
    );
    let another = ui.change(
        "guide-model-choices",
        ui.tr("Choose another model", "Выбрать другую модель"),
        Target::GuideModelChoices,
    );
    ui.chosen("speech-on-this-pc", words, &spoken, Some(another), shown)
}

/// The models that run on this PC: what each is for in plain words, then its
/// name and size. The chosen one says how its download is going. The pages
/// of setup have fixed controls for the models it recommends.
fn model_rows(desktop: &Desktop, show_all: bool, setup: bool, ui: Ui<'_>) -> Div {
    let style = ui.style;
    let selected = &desktop.settings.local_speech;
    let status = ModelStatus::of(desktop, style);
    let ready = local_model_ready(desktop);
    let row = |id: SharedString,
               title: String,
               mut detail: String,
               model: &DesktopLocalSpeechModel,
               press: Press| {
        let chosen = model == selected;
        if chosen && ready {
            detail = format!("{detail} · {}", ui.tr("downloaded", "загружена"));
        }
        ui.option(
            id,
            title,
            Some(detail.into()),
            chosen.then(|| (status.in_row(ui), status.words.is_some())),
            (Mark::Radio, chosen),
            press,
        )
    };
    // The question stands under the row that raised it, where the person is
    // looking and its buttons are in reach.
    let question = |model: &DesktopLocalSpeechModel| {
        (desktop.local_model.waiting.as_ref() == Some(model))
            .then(|| switch_question(model.clone(), ui).into_any_element())
    };
    let parakeet = DesktopLocalSpeechModel::Parakeet;
    let mut detail = format!(
        "{} · Parakeet · {}",
        ui.tr("Recommended", "Рекомендуется"),
        parakeet_languages(style)
    );
    let sized = |model: &DesktopLocalSpeechModel| model != selected || !status.names_size;
    if let Some(bytes) = parakeet_bytes().filter(|_| sized(&parakeet)) {
        detail = format!("{detail} · {}", size_label(bytes, style));
    }
    let list = page::stack()
        .gap(px(space::XXS))
        .child(row(
            "select-local-parakeet".into(),
            ui.tr("Fast and accurate", "Быстрая и точная").into(),
            detail,
            &parakeet,
            match setup {
                true => Target::ChooseLocalParakeet.into(),
                false => AudioChoice::Parakeet.into(),
            },
        ))
        .children(question(&parakeet));
    if !WHISPER_ENGINE_LINKED {
        let copy = ui.tr(
            "Whisper is unavailable in this build.",
            "Whisper недоступен в этой сборке.",
        );
        return list.when(*selected == parakeet, |list| {
            list.child(inset(ui.sentence(copy)))
        });
    }
    let Ok(models) = whisper_models() else {
        let copy = ui.tr(
            "The bundled Whisper list could not be read. Reinstall Freely to use Whisper.",
            "Не удалось прочитать список моделей Whisper. Переустановите Freely, чтобы пользоваться Whisper.",
        );
        return list.child(inset(ui.trouble(Tone::Warning, copy, None)));
    };
    let rows = models.iter().enumerate().flat_map(|(index, model)| {
        let manifest = model.manifest();
        let selection = DesktopLocalSpeechModel::Whisper {
            model_id: manifest.id.clone(),
        };
        let asked = question(&selection);
        if asked.is_none() && !show_whisper_model(model, selected, show_all) {
            return Vec::new();
        }
        let recommended = model.is_fast_recommendation() || model.is_quality_recommendation();
        let (title, detail) =
            whisper_copy(model, show_all || !recommended, sized(&selection), style);
        let press = if setup && model.is_quality_recommendation() {
            Target::ChooseLocalWhisperQuality.into()
        } else if setup && model.is_fast_recommendation() {
            Target::ChooseLocalWhisperFast.into()
        } else {
            AudioChoice::WhisperVariant(manifest.id.clone()).into()
        };
        let id = format!("select-local-whisper-{index}");
        let row = row(id.into(), title, detail, &selection, press);
        std::iter::once(row.into_any_element())
            .chain(asked)
            .collect::<Vec<AnyElement>>()
    });
    list.children(rows)
}

/// The button under the models that lists every variant. It opens and closes
/// the list itself, so Narrator stays on it.
fn all_variants(
    id: &'static str,
    open: bool,
    kind: Kind,
    press: impl Into<Press>,
    ui: Ui<'_>,
) -> Stateful<Div> {
    let label = if open {
        ui.tr("Show fewer variants", "Показать меньше вариантов")
    } else {
        ui.tr("Show all variants", "Показать все варианты")
    };
    ui.unfolds(id, label, label, open, kind, press)
}

/// The models with the way to all of their variants, on a page of setup. In
/// the guide the fixed control of the list closes the page itself.
pub(super) fn model_choices(desktop: &Desktop, guided: bool, ui: Ui<'_>) -> Div {
    let open = desktop.chooser == Some(SourceChooser::Models);
    let id = "all-model-variants";
    page::rows()
        .child(model_rows(desktop, open, true, ui))
        .when(WHISPER_ENGINE_LINKED, |list| {
            list.child(match guided {
                true => {
                    let press = AudioChoice::Toggle(SourceChooser::Models, desktop.chooser);
                    all_variants(id, open, Kind::Button, press, ui)
                }
                false => {
                    let kind = Kind::Opens(Disclosure::Models, open);
                    all_variants(id, open, kind, Target::GuideModelChoices, ui)
                }
            })
        })
}

/// The model on this PC in Settings, as a card with every way to change it.
/// While a service writes the text, only a download that still runs is left.
pub(super) fn render_model(
    desktop: &Desktop,
    options_open: bool,
    show_recommendations: bool,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let ui = Ui {
        style,
        frame: accessibility,
        cx,
    };
    let heading = group(style, ui.tr("Speech model", "Модель речи"), None);
    if desktop.settings.cloud_speech.is_some() {
        let status = ModelStatus::of(desktop, style);
        return heading.child(card(
            style,
            page::stack()
                .px(px(page::ROW_REACH))
                .py(px(space::S))
                .child(page::row_title(model_name(desktop, true)))
                .child(status.in_row(ui)),
        ));
    }
    let list = page::stack()
        .child(model_rows(desktop, options_open, false, ui))
        .when(WHISPER_ENGINE_LINKED, |list| {
            list.child(all_variants(
                "local-model-options",
                options_open,
                Kind::Button,
                AudioChoice::Toggle(SourceChooser::Models, desktop.chooser),
                ui,
            ))
        });
    let folder = desktop
        .local_model
        .installation
        .as_deref()
        .filter(|_| !show_recommendations)
        .and_then(|model| model.installers().next())
        .and_then(|installer| Some(installer.installation_path().parent()?.to_path_buf()))
        .filter(|folder| !folder.as_os_str().is_empty())
        .map(|folder| {
            let copy = format!(
                "{} {}",
                ui.tr("Kept in", "Хранится в папке"),
                folder.display()
            );
            let words = page::stack().child(kit::help(style.theme, copy.clone()));
            ui.read(words.text_size(text::caption()), copy)
        });
    heading.child(card(style, list)).children(folder)
}

/// Choosing another model while one downloads stops that download.
fn switch_question(model: DesktopLocalSpeechModel, ui: Ui<'_>) -> Div {
    let title = ui.tr("Stop the current download?", "Остановить текущую загрузку?");
    let body = ui.tr(
        "Switching models stops the download in progress. You can resume it later.",
        "При смене модели текущая загрузка остановится. Её можно будет продолжить позже.",
    );
    let marker = ui.says(&format!("{title} {body}"));
    page::stack()
        .relative()
        .my(px(space::XS))
        .children(marker)
        .child(
            kit::banner(Tone::Warning, title)
                .body(body)
                .action(ui.button(
                    "confirm-model-switch",
                    ui.tr("Switch model", "Сменить модель"),
                    Role::Secondary,
                    None,
                    AudioChoice::SwitchModel(model),
                ))
                .action(ui.button(
                    "keep-model-download",
                    ui.tr("Keep downloading", "Продолжить загрузку"),
                    Role::Quiet,
                    None,
                    AudioChoice::KeepDownload,
                ))
                .build(ui.style.theme),
        )
}

/// What a Whisper model is for, then its name, size and need. Several
/// variants of a model are for the same thing, so with `show_precision` the
/// name leads. The size is left out while the model's status names it.
fn whisper_copy(
    model: &WhisperModel,
    show_precision: bool,
    show_size: bool,
    style: Style,
) -> (String, String) {
    let purpose = match model.profile {
        WhisperProfile::Base => style.t(
            "About 100 languages, quickest",
            "Около 100 языков, быстрее всех",
        ),
        WhisperProfile::Small => style.t(
            "About 100 languages, balanced",
            "Около 100 языков, золотая середина",
        ),
        WhisperProfile::Medium => style.t(
            "About 100 languages, more accurate and slower",
            "Около 100 языков, точнее и медленнее",
        ),
        WhisperProfile::LargeV3Turbo => style.t(
            "About 100 languages, most accurate",
            "Около 100 языков, точнее всех",
        ),
    };
    let manifest = model.manifest();
    let name = freely_desktop::onboarding::whisper_name(&manifest.id);
    let (title, mut detail) = if show_precision {
        let precision = match model.precision {
            WhisperPrecision::Original => style.t("full size", "полная"),
            WhisperPrecision::Q8Zero => style.t("balanced", "сбалансированная"),
            WhisperPrecision::Q5Zero | WhisperPrecision::Q5One => style.t("compact", "компактная"),
        };
        (format!("{name}, {precision}"), purpose.to_owned())
    } else {
        (purpose.to_owned(), name.to_owned())
    };
    if show_size {
        detail = format!("{detail} · {}", size_label(manifest.bytes, style));
    }
    let memory = model.memory_budget_mib.div_ceil(1024);
    let memory = match style.russian() {
        false => format!("up to {memory} GB of memory"),
        true => format!("до {memory} ГБ памяти"),
    };
    (title, format!("{detail} · {memory}"))
}

fn show_whisper_model(
    model: &WhisperModel,
    selected: &DesktopLocalSpeechModel,
    show_all: bool,
) -> bool {
    show_all
        || model.is_fast_recommendation()
        || model.is_quality_recommendation()
        || matches!(selected, DesktopLocalSpeechModel::Whisper { model_id } if model_id == &model.manifest().id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_storage::InterfaceLanguage::{English, Russian};

    #[test]
    fn preparation_shows_pinned_recommendations_and_keeps_a_custom_selection() {
        let models = whisper_models().unwrap();
        let choices = |selected, show_all| {
            models
                .iter()
                .filter(|model| show_whisper_model(model, selected, show_all))
                .map(|model| model.manifest().id.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            choices(&DesktopLocalSpeechModel::Parakeet, false),
            ["whisper-base-q5_1", "whisper-large-v3-turbo"]
        );
        let selected = DesktopLocalSpeechModel::Whisper {
            model_id: "whisper-small-q5_1".into(),
        };
        assert_eq!(
            choices(&selected, false),
            [
                "whisper-base-q5_1",
                "whisper-small-q5_1",
                "whisper-large-v3-turbo"
            ]
        );
        assert_eq!(choices(&selected, true).len(), models.len());
    }

    #[test]
    fn a_download_names_one_unit_for_what_is_done_and_what_there_is() {
        let label = |done, total, language| transfer_label(done, total, Style::for_tests(language));
        assert_eq!(label(248_400_000, 671_000_000, English), "248 of 671 MB");
        assert_eq!(label(400_000_000, 1_600_000_000, Russian), "0,4 из 1,6 ГБ");
        // A late report never says that more arrived than there is.
        assert_eq!(label(700_000_000, 671_000_000, English), "671 of 671 MB");
    }

    #[test]
    fn a_model_says_what_it_is_for_before_its_name() {
        let models = whisper_models().unwrap();
        let quality = models
            .iter()
            .find(|model| model.is_quality_recommendation())
            .unwrap();
        let (title, detail) = whisper_copy(quality, false, true, Style::for_tests(English));
        assert_eq!(title, "About 100 languages, most accurate");
        assert!(detail.starts_with("Whisper Large v3 Turbo · 1.6 GB · up to "));
        // The size is left out where the status under the row names it.
        let (title, detail) = whisper_copy(quality, true, false, Style::for_tests(Russian));
        assert_eq!(title, "Whisper Large v3 Turbo, полная");
        assert!(detail.starts_with("Около 100 языков, точнее всех · до "));
    }

    #[test]
    fn every_whisper_variant_has_a_name_of_its_own() {
        for language in [English, Russian] {
            let mut names: Vec<_> = whisper_models()
                .unwrap()
                .iter()
                .map(|model| whisper_copy(model, true, true, Style::for_tests(language)).0)
                .collect();
            let count = names.len();
            names.sort();
            names.dedup();
            assert_eq!(names.len(), count);
        }
    }
}
