//! First-run setup: one question on each page, its place on the waterline and
//! one way on in the water. The pages change the same settings as Prepare and
//! Settings, and the start goes through the same path.
use super::answers::{selected_answer, shared_with};
use super::audio::{audio_page, chosen_model, model_choices, ModelStatus};
use super::languages::speech_language;
use super::page::{self, Screen, Steps};
use super::setup::parts::{inset, Kind, Next, Press, Ui};
use super::setup::{
    answer_model, failed_start, missing_source, no_source, rows, start_reason, with_start,
    ModelProgress, Requirement, Summary,
};
use super::speech::{cloud_offer, cloud_title, saved_places};
use super::Style;
use crate::windows_app::accessibility::{Frame, Target};
use crate::windows_app::answer_setup::Way;
use crate::windows_app::audio_choices::Action as AudioChoice;
use crate::windows_app::{can_choose_whisper_language, Desktop, SetupWindow, Step};
use freely_desktop::icons::{icon_sized, Icon};
use freely_desktop::kit;
use freely_desktop::theme::{space, text, Tone};
use freely_desktop::windows_onboarding::{Action, Audio, Guide};
use freely_storage::InterfaceLanguage;
use gpui::{div, prelude::*, px, rems, rgb, Context, Div};

/// Where a page stands among the five steps, Welcome included.
fn place(step: Step, style: Style) -> Steps {
    let russian = style.russian();
    Steps {
        labels: Step::ALL
            .iter()
            .map(|step| step.label(russian).into())
            .collect(),
        current: step.number() - 1,
        position: step.progress(russian).into(),
        // The headline's element says the position too.
        marker: None,
    }
}

/// A page of `step`. Its headline says the place in setup to a screen reader.
fn step_page(
    id: &'static str,
    step: Step,
    headline: &'static str,
    body: Div,
    ui: Ui<'_>,
) -> Screen {
    // A question ends in its own mark.
    let stop = if headline.ends_with('?') { "" } else { "." };
    let position = step.position(ui.style.russian());
    let spoken = format!("{headline}{stop} {position}");
    Screen::new(id, headline, body)
        .named(ui.announces(Target::WelcomeIntro, &spoken))
        .steps(place(step, ui.style))
}

pub(super) fn render(
    guide: Guide,
    desktop: &Desktop,
    view: &SetupWindow,
    frame: Option<&Frame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Screen {
    let ui = Ui { style, frame, cx };
    let guide = Pages {
        guide,
        desktop,
        view,
        ui,
    };
    // The way to Review looks at the sources once more.
    let confirming = match desktop.onboarding {
        Some(Step::Answers) => true,
        Some(Step::Speech) => view.reviewing,
        _ => false,
    };
    if confirming && desktop.sources.busy {
        return guide.checking_sources();
    }
    match guide.guide.step {
        Step::Welcome => guide.welcome(),
        Step::Audio => guide.audio(),
        Step::Speech
            if view.local_model_options_open && desktop.settings.cloud_speech.is_none() =>
        {
            guide.models()
        }
        Step::Speech => guide.speech(),
        Step::Answers => guide.answers(),
        Step::Ready => guide.review(),
    }
}

struct Pages<'a> {
    guide: Guide,
    desktop: &'a Desktop,
    view: &'a SetupWindow,
    ui: Ui<'a>,
}

impl Pages<'_> {
    /// The way back, unless the step was opened from Review: there the way
    /// on already leads back to it.
    fn back(&self, screen: Screen) -> Screen {
        let ui = self.ui;
        let back = (!self.view.returns_to_review())
            .then(|| ui.way_back("guide-back", ui.tr("Back", "Назад"), Target::GuideBack));
        screen.back(back)
    }

    /// Why the step cannot go on yet, beside its button. UI Automation reads
    /// it as what Start is waiting for.
    fn waits(&self, screen: Screen, reason: &'static str) -> Screen {
        screen.reason(reason, self.ui.announces(Target::StartRequirements, reason))
    }

    fn onward(&self, label: &'static str) -> &'static str {
        match self.view.returns_to_review() {
            true => self.ui.tr("Back to review", "Вернуться к проверке"),
            false => label,
        }
    }

    fn checking_sources(&self) -> Screen {
        let ui = self.ui;
        let checking = ui.tr(
            "Checking that your audio sources are still available…",
            "Проверяем доступность выбранных источников звука…",
        );
        let note = page::working_note("guide-checking-sources", checking);
        let step = self.desktop.onboarding.unwrap_or(Step::Answers);
        let title = match step {
            Step::Speech => speech_question(ui.style),
            _ => answers_question(ui.style),
        };
        let body = page::stack().child(ui.read(note, checking));
        step_page("guide-checking", step, title, body, ui)
    }

    fn welcome(&self) -> Screen {
        let ui = self.ui;
        let style = ui.style;
        let title = ui.tr("Welcome to Freely.", "Добро пожаловать в Freely.");
        let promise = ui.tr(
            "Both sides of your call, written down as you talk.\nAnd an answer when you want one.",
            "Обе стороны разговора сразу в тексте.\nА когда нужен ответ, Freely его предложит.",
        );
        let privacy = ui.tr(
            "Your audio stays on this PC unless you say otherwise.",
            "Звук остаётся на этом компьютере, если вы сами не решите иначе.",
        );
        // Windows has no keys that show Freely, but its icon does.
        let place = ui.tr(
            "Freely lives in the notification area. Click its icon to show it.",
            "Freely живёт в области уведомлений. Нажмите на значок, чтобы показать его.",
        );
        // The headline's element says the whole page, so nothing under it has
        // one of its own but the language.
        let position = Step::Welcome.position(style.russian());
        let spoken = format!(
            "{title} {} {privacy} {place} {position}",
            promise.replace('\n', " ")
        );
        let words = page::paragraph(
            promise,
            text::reading(),
            text::reading_line(),
            style.theme.palette.ink,
        )
        .max_w(rems(28.));
        let languages = self.languages();
        let note = page::note(Icon::Shield, privacy);
        let body = page::adaptive(move |room, _| {
            let languages = page::whole(languages);
            let first = if room.wide() {
                div()
                    .flex()
                    .items_start()
                    .gap(px(space::L))
                    .child(words.flex_1().min_w_0())
                    .child(div().flex_none().child(languages))
            } else {
                page::stack()
                    .gap(px(space::S))
                    .child(div().flex().child(languages))
                    .child(words)
            };
            let gap = if room.tight() { space::S } else { space::L };
            // The water has no room for the line about the icon here.
            let place = (!room.wide()).then(|| page::note(Icon::Info, place));
            let notes = page::stack().gap(px(space::S)).child(note).children(place);
            page::stack().gap(px(gap)).child(first).child(notes)
        });
        let screen = Screen::new("welcome", title, page::stack().child(body))
            .named(ui.announces(Target::WelcomeIntro, &spoken))
            .welcome()
            .promise(place, None::<Div>);
        ui.forward(
            screen,
            Next {
                id: "welcome-start",
                label: Step::Welcome.next(style.russian()),
                press: Target::WelcomeStart.into(),
            },
        )
    }

    /// The current language is a lifted segment; the other one switches the
    /// interface and says so in its own words.
    fn languages(&self) -> Div {
        let ui = self.ui;
        let theme = ui.style.theme;
        let segment = |language, id, name| {
            let selected = ui.style.language == language;
            let segment = kit::segment(theme, id, name, selected);
            if selected {
                // Stays focusable, so keyboard users find the current
                // language; read in place, before the switch.
                let label = ui.tr("Language", "Язык");
                let current = format!("{label} · {name}");
                segment
                    .relative()
                    .children(ui.announces(Target::WelcomeLanguageCurrent, &current))
            } else {
                ui.wire(
                    segment,
                    ui.style.alternate_language(),
                    Kind::Button,
                    Target::WelcomeLanguage,
                )
            }
        };
        kit::segmented(theme)
            .child(segment(
                InterfaceLanguage::English,
                "welcome-language-english",
                "English",
            ))
            .child(segment(
                InterfaceLanguage::Russian,
                "welcome-language-russian",
                "Русский",
            ))
    }

    fn audio(&self) -> Screen {
        let ui = self.ui;
        let style = ui.style;
        let title = ui.tr("Who should Freely hear?", "Кого должен слышать Freely?");
        let audio = &self.desktop.settings.preferences.audio;
        // Windows asks nobody, and Freely learns whether it may listen only
        // when a meeting starts.
        let permission = audio.microphone_enabled.then(|| {
            let hint = ui.tr(
                "Windows has to let desktop apps use the microphone.",
                "В Windows должен быть разрешён доступ классических приложений к микрофону.",
            );
            let settings = ui.change(
                "guide-mic-settings",
                ui.tr("Microphone settings", "Настройки микрофона"),
                Target::GuidePrivacy,
            );
            inset(
                page::stack()
                    .pt(px(space::M))
                    .gap(px(space::XS))
                    .child(ui.read(page::note(Icon::Shield, hint), hint))
                    .child(
                        div()
                            .flex()
                            // In line with the words over it.
                            .pl(rems(1.))
                            .child(page::whole(settings)),
                    ),
            )
        });
        let screen = step_page(
            "guide-audio",
            Step::Audio,
            title,
            audio_page(self.desktop, permission, ui),
            ui,
        );
        let ready = self.guide.next(Action::ConfirmAudio).is_some();
        let screen = match ready {
            true => screen,
            false => self.waits(screen, audio_reason(self.guide.audio, style)),
        };
        self.back(ui.forward(
            screen,
            Next {
                id: "guide-confirm-audio",
                label: self.onward(Step::Audio.next(style.russian())),
                press: Press::from(Target::GuideConfirmAudio).held(!ready),
            },
        ))
    }

    /// The two places where speech can become text. This PC is the choice
    /// until the user connects a service.
    fn speech(&self) -> Screen {
        let ui = self.ui;
        let style = ui.style;
        let desktop = self.desktop;
        let local = desktop.settings.cloud_speech.is_none();
        let status = ModelStatus::of(desktop, style);
        let places = match local {
            true => page::rows()
                .gap(px(space::S))
                .child(chosen_model(desktop, ui, &status))
                .child(ui.place(
                    "speech-in-the-cloud",
                    cloud_title(style),
                    cloud_offer(style),
                    false,
                    AudioChoice::SpeechSettings,
                )),
            false => saved_places(desktop, ui),
        };
        let body = page::stack()
            .gap(px(space::L))
            .child(places)
            .children(self.speech_language());
        let screen = step_page(
            "guide-speech",
            Step::Speech,
            speech_question(style),
            body,
            ui,
        );
        let settled = self.guide.next(Action::ConfirmSpeech).is_some();
        let action = status.action.filter(|_| local);
        let onward = Next {
            id: "guide-confirm-speech",
            label: self.onward(Step::Speech.next(style.russian())),
            press: Press::from(Target::GuideConfirmSpeech).held(!settled),
        };
        self.back(match action {
            // A running download offers Cancel beside the way on. Only Start
            // waits for the model, on Review.
            Some(cancel) if settled && cancel.cancels() => {
                let promise = ui.tr(
                    "The download goes on by itself",
                    "Загрузка продолжится сама",
                );
                let screen = screen.promise(promise, ui.says(promise));
                let cancel = Next {
                    id: cancel.id,
                    label: cancel.label,
                    press: cancel.target.into(),
                };
                ui.forward(ui.other(screen, cancel), onward)
            }
            // Until the model is on its way, that is the step to take.
            Some(action) if !settled => {
                let mut button = page::primary(action.id, action.label);
                if let Some(glyph) = action.glyph {
                    button = button.icon(glyph);
                }
                let next = Next {
                    id: action.id,
                    label: action.label,
                    press: action.target.into(),
                };
                screen.primary(action.label, ui.large(button, next))
            }
            _ if settled => ui.forward(screen, onward),
            _ => {
                let missing = match local {
                    true => Requirement::SpeechModel(ModelProgress::of(desktop)),
                    false => Requirement::SpeechConnection,
                };
                ui.forward(self.waits(screen, missing.copy(style)), onward)
            }
        })
    }

    fn speech_language(&self) -> Option<Div> {
        let settings = &self.desktop.settings;
        can_choose_whisper_language(settings)
            .then(|| speech_language(&settings.preferences.audio.speech_language, None, self.ui))
    }

    /// The models that run on this PC. A choice applies at once.
    fn models(&self) -> Screen {
        let ui = self.ui;
        let copy = ui.tr(
            "They all run on this PC and work offline.",
            "Все они работают на этом компьютере, интернет не нужен.",
        );
        let body = page::stack()
            .gap(px(space::L))
            .child(page::explained(
                ui.sentence(copy),
                model_choices(self.desktop, true, ui),
                space::L,
            ))
            .children(self.speech_language());
        let title = ui.tr("Choose a speech model", "Выберите модель речи");
        let screen = step_page("guide-speech-models", Step::Speech, title, body, ui);
        let next = Next {
            id: "guide-model-choices",
            label: ui.tr("Done", "Готово"),
            press: Target::GuideModelChoices.into(),
        };
        let button = page::primary(next.id, next.label).icon(Icon::Check);
        screen.primary(next.label, ui.large(button, next))
    }

    fn answers(&self) -> Screen {
        let ui = self.ui;
        let style = ui.style;
        let desktop = self.desktop;
        let refused = desktop.answers_rejected();
        let connected =
            answer_model(desktop, style).filter(|_| self.guide.next(Action::UseAnswers).is_some());
        let sharing = match &connected {
            Some((_, provider)) => shared_with(Way::saved(&desktop.settings), provider, style),
            None => shared_with(None, "", style),
        };
        let connect = |label| Next {
            id: "guide-connect",
            label,
            press: Target::ConnectAnswers.into(),
        };
        let page = page::stack().gap(px(space::L));
        let (title, body, next) = if let Some((model, provider)) = connected {
            let change = ui.tr("Change connection", "Изменить подключение");
            let change = ui.change("guide-connect", change, Target::ConnectAnswers);
            let spoken =
                selected_answer(desktop, style).unwrap_or_else(|| format!("{provider} · {model}"));
            let chosen = ui.chosen(
                "saved-connection",
                page::row_text(model, Some(provider.into())),
                &spoken,
                Some(change),
                false,
            );
            let next = Next {
                id: "guide-use-answers",
                label: ui.tr("Use this AI", "Использовать"),
                press: Target::GuideUseAnswers.into(),
            };
            (
                ui.tr("Use this AI?", "Использовать этот ИИ?"),
                page.child(page::rows().child(chosen)),
                next,
            )
        } else if refused {
            // Recovery comes before anything else on the page.
            let notice = ui.tr(
                "The saved AI refused access. Connect it again, or go on without AI.",
                "Сохранённый ИИ отказал в доступе. Подключите его заново или продолжите без ИИ.",
            );
            (
                answers_question(style),
                page.child(ui.trouble(Tone::Danger, notice, None))
                    .child(self.offers()),
                connect(ui.tr("Reconnect AI", "Подключить заново")),
            )
        } else {
            let optional = ui.tr(
                "AI answers are optional. You can connect AI later in Settings.",
                "Они нужны не всем. Подключить ИИ можно и позже в настройках.",
            );
            (
                answers_question(style),
                page.child(ui.sentence(optional)).child(self.offers()),
                connect(ui.tr("Connect AI", "Подключить ИИ")),
            )
        };
        let screen = step_page(
            "guide-answers",
            Step::Answers,
            title,
            body.child(ui.sentence(sharing)),
            ui,
        );
        let later = Next {
            id: "guide-transcript",
            label: ui.tr("Not now", "Не сейчас"),
            press: Target::GuideTranscriptionOnly.into(),
        };
        self.back(ui.forward(ui.other(screen, later), next))
    }

    /// What AI adds to a call, in the words of the moments it helps with.
    fn offers(&self) -> Div {
        let ui = self.ui;
        let p = ui.style.theme.palette;
        let offer = |glyph: Icon, copy: &'static str| {
            div()
                .flex()
                .gap(px(space::L))
                .child(
                    // Beside the first line, also when the words need two.
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .h(text::reading_line())
                        .child(icon_sized(glyph, rems(1.25)).text_color(rgb(p.insight))),
                )
                .child(page::side(
                    128.,
                    ui.read(
                        page::paragraph(copy, text::reading(), text::reading_line(), p.ink),
                        copy,
                    ),
                ))
        };
        page::stack()
            .gap(px(space::M))
            .py(px(space::S))
            .child(offer(
                Icon::Say,
                ui.tr(
                    "A reply you can say out loud, right when you need it",
                    "Готовая реплика как раз тогда, когда она нужна",
                ),
            ))
            .child(offer(
                Icon::Clarify,
                ui.tr(
                    "A question to ask when something is unclear",
                    "Уточняющий вопрос, если что-то непонятно",
                ),
            ))
            .child(offer(
                Icon::Summary,
                ui.tr(
                    "The last few minutes in short, if you lost the thread",
                    "Коротко о последних минутах, если вы отвлеклись",
                ),
            ))
    }

    /// The rows of Prepare, where each leads back to its step. A start that
    /// failed is the headline here too.
    fn review(&self) -> Screen {
        let ui = self.ui;
        let style = ui.style;
        let summary = Summary::new(self.desktop, self.view, style, ui.cx);
        let reason = start_reason(self.desktop, self.view, style, ui.cx);
        let title = match reason {
            None => ui.tr(
                "Ready for your first meeting",
                "Всё готово к первой встрече",
            ),
            Some(_) => ui.tr("Almost ready", "Почти готово"),
        };
        let consent = self.desktop.settings.cloud_speech.is_some().then(|| {
            let copy = ui.tr(
                "You approve sending the audio before each meeting.",
                "Отправку звука вы подтверждаете перед каждой встречей.",
            );
            ui.read(page::note(Icon::Shield, copy), copy)
        });
        // The guide has no Settings of its own, and nobody has to start a
        // meeting to get there.
        let options = ui.change(
            "guide-options",
            ui.tr("More meeting options", "Другие настройки встречи"),
            Target::GuideMoreOptions,
        );
        let options = div().flex().ml(ui.outdent(10.)).child(page::whole(options));
        let body = page::stack()
            .gap(px(space::L))
            .child(rows(&summary, self.desktop, true, ui))
            .children(consent)
            .child(options);
        let screen = match self.desktop.start_failure() {
            None => step_page("guide-ready", Step::Ready, title, body, ui),
            Some(error) => failed_start(
                |headline, body| step_page("guide-ready", Step::Ready, headline, body, ui),
                error,
                body,
                ui.frame,
                style,
                ui.cx,
            ),
        };
        let screen = self.back(screen);
        with_start(screen, reason, ui.frame, style, ui.cx)
    }
}

fn speech_question(style: Style) -> &'static str {
    style.t(
        "Where should speech become text?",
        "Где превращать речь в текст?",
    )
}

fn answers_question(style: Style) -> &'static str {
    style.t("Want AI answers?", "Нужны ответы ИИ?")
}

/// Why the audio step cannot go on. What is missing stands in its column.
fn audio_reason(audio: Audio, style: Style) -> &'static str {
    match audio {
        Audio::Checking => style.t("Looking for sources…", "Ищем источники звука…"),
        Audio::Disabled => no_source(style),
        Audio::MissingMicrophone | Audio::MissingApplication | Audio::Selected => {
            missing_source(style)
        }
    }
}
