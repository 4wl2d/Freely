//! First run: Welcome, then one question a page. Only the choices scroll.
//! The headline above them and the way on below stay in reach in a short
//! panel or with large text.
//!
//! Five numbered steps, as on Windows: Welcome, Audio, Transcription, AI
//! answers and Review. The sun travels along the waterline from step to
//! step; the water holds Back on the left and the page's one primary action
//! on the right, with the reason beside it when it has to wait.
use super::controls::{
    disabled_primary, finish, page_failure, primary, secondary, show_settings_button, start_button,
    PrimaryAction,
};
use super::page::{self, adaptive, one_line, snug, Adaptive, Fit, Sides, Steps, Water};
use super::setup::{self, connection, Summary, SummaryRow};
use super::speech::{self, model_action_button, ActionSize, ChoiceList};
use super::{Preparation, Section, ToggleHint};
use crate::appearance::{scaled_length, theme, PANEL_INSET};
use crate::model::{ModelAction, ModelControlOrigin, ModelState};
use crate::native::meeting_accessibility::{ControlState, Frame, Target};
use crate::view::welcome::{Action, SetupPage};
use crate::view::{cloud_speech_ui, meant, text, PanelView};
use crate::Message;
use freely_desktop::horizon;
use freely_desktop::icons::{icon_sized, Icon};
use freely_desktop::kit::{self, Mark};
use freely_desktop::onboarding::Step;
use freely_desktop::theme::{space, text as type_size, Theme, Tone};
use freely_mac_host::protocol::{MeetingLanguage, MeetingMicrophone, MeetingSystemAudio};
use gpui::{div, prelude::*, px, rems, rgb, AnyElement, Div, SharedString, Stateful};

struct Guide<'a> {
    choices: ChoiceList<'a>,
    view: &'a PanelView,
    language: MeetingLanguage,
    step: Step,
    theme: Theme,
}

type Button = Stateful<Div>;

/// What one step contributes: its question, the choices that scroll under
/// it, and its actions in the water.
struct Page {
    title: &'static str,
    body: Div,
    /// The two lists that `body` says something about.
    sides: Option<Sides>,
    primary: Option<Adaptive>,
    reason: Option<SharedString>,
    /// Said beside the primary where there is room for it.
    promise: Option<&'static str>,
    others: Vec<Adaptive>,
}

impl Page {
    fn new(title: &'static str, body: Div, primary: Adaptive) -> Self {
        Self {
            title,
            body,
            sides: None,
            primary: Some(primary),
            reason: None,
            promise: None,
            others: Vec::new(),
        }
    }
}

/// The guide's messages open the list, one step above its first line.
pub(super) fn notice_above(notice: Div) -> Div {
    notice.pb(px(space::L))
}

pub(crate) fn render(
    prep: &Preparation,
    view: &PanelView,
    accessibility: Option<&Frame>,
    notice: Option<Div>,
) -> Stateful<Div> {
    let language = prep.choices.interface_language;
    let step = prep
        .page
        .step()
        .expect("returning users have a separate setup page");
    let guide = Guide {
        choices: ChoiceList {
            prep,
            origin: ModelControlOrigin::Preparation,
            accessibility,
            send: &view.send,
            held: view.settings_hold_setup(),
        },
        view,
        language,
        step,
        theme: theme(),
    };
    let frame = div()
        .id("first-launch-guide")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0();
    if prep.submitting {
        setup::starting(frame, &guide.choices, view)
    } else if prep.page == SetupPage::Welcome {
        guide.welcome(frame, notice)
    } else {
        guide.step(frame, step, notice)
    }
}

impl Guide<'_> {
    fn tr(&self, en: &'static str, ru: &'static str) -> &'static str {
        text(self.language, en, ru)
    }

    fn russian(&self) -> bool {
        self.language == MeetingLanguage::Russian
    }

    /// A step after Welcome.
    fn step(&self, frame: Stateful<Div>, step: Step, notice: Option<Div>) -> Stateful<Div> {
        let prep = self.choices.prep;
        let view = self.view;
        let accessibility = self.choices.accessibility;
        let action = view.page_primary_action(prep);
        let mut page = match prep.page {
            SetupPage::Audio => self.audio(action),
            SetupPage::Speech => self.speech(action),
            SetupPage::Models => self.models(),
            SetupPage::Answers | SetupPage::AnswerConnections => self.answers(action),
            SetupPage::Ready => self.review(),
            SetupPage::Welcome | SetupPage::Preparation => unreachable!(),
        };
        // While Settings holds the guide's choices, every step waits for it:
        // its controls are dimmed, and the water says why and offers the way
        // back, as Review does beside Start.
        let waiting = settings_wait(prep, view);
        if let Some(reason) = waiting {
            page.reason = Some(reason.into());
            page.others
                .extend(show_settings_button(prep, view, accessibility));
        }
        let failure = (prep.page == SetupPage::Ready)
            .then(|| page_failure(prep, view))
            .flatten();
        let headline = match &failure {
            Some(failure) => failure.headline(&self.choices),
            None => {
                page::headline(page.title).marker(self.marker(Target::WelcomeTitle, page.title))
            }
        };
        let id = ("onboarding-page", prep.page as usize);
        let notice = notice.map(notice_above);
        let list = match page.sides {
            Some(sides) => page::list_under(id, notice, page.body, sides).into_any_element(),
            None => {
                let body = div()
                    .children(notice)
                    .children(failure.map(|failure| failure.body(&self.choices, view)))
                    .child(page.body.flex().flex_col().flex_none());
                page::list(id, body).into_any_element()
            }
        };
        // On a step that Review opened the way on already leads back to it.
        let returns = prep.review_detour.is_some()
            && matches!(prep.page, SetupPage::Audio | SetupPage::Speech)
            && action.is_some();
        let show_back = prep.page != SetupPage::Models && !returns;
        let back = |button: fn(&'static str, &'static str, bool) -> Button| {
            show_back.then(|| {
                let label = self.tr("Back", "Назад");
                self.bind(
                    button(Target::WelcomeBack.identifier(), label, self.choices.held),
                    Target::WelcomeBack,
                    label,
                    Action::Back(prep.page),
                )
            })
        };
        let mut water = Water::default()
            .steps(self.place(step))
            .lead(back(page::way_back))
            .short_lead(back(page::short_way_back));
        if let Some(reason) = page.reason {
            // A step that waits reads its reason as the preparation status,
            // as Start does on Prepare.
            let marker = self.marker(Target::PreparationStatus, reason.clone());
            water = water.reason(reason, marker);
        } else if let Some(promise) = page.promise {
            let marker = self.marker(Target::PreparationStatus, promise);
            water = water.promise(promise, marker);
        }
        for other in page.others {
            water = water.other(Some(other));
        }
        frame
            .child(headline)
            .child(list)
            .child(water.primary(page.primary))
    }

    /// The five numbered steps, Welcome first, as on Windows.
    fn place(&self, step: Step) -> Steps {
        Steps {
            labels: Step::ALL
                .iter()
                .map(|step| step.label(self.russian()).into())
                .collect(),
            current: step.number() - 1,
            position: step.progress(self.russian()).into(),
            marker: self.progress_marker(step),
        }
    }

    fn progress_marker(&self, step: Step) -> Option<AnyElement> {
        self.choices.accessibility.map(|frame| {
            frame
                .marker(
                    Target::SetupProgress,
                    self.tr("Setup progress", "Ход настройки").into(),
                    Some(step.progress(self.russian())),
                )
                .into_any_element()
        })
    }

    /// The VoiceOver element of words that are drawn as they are read.
    fn marker(&self, target: Target, words: impl Into<SharedString>) -> Option<AnyElement> {
        let words = words.into().to_string();
        self.choices.accessibility.map(|frame| {
            frame
                .marker(target, words.clone(), Some(words))
                .into_any_element()
        })
    }

    fn next(&self, target: Target, label: &'static str, action: Action) -> Button {
        let button = if self.choices.held {
            disabled_primary(target.identifier(), label)
        } else {
            primary(target.identifier(), label)
        };
        self.bind(button, target, label, action)
    }

    /// The page's primary in the water.
    fn onward(&self, target: Target, label: &'static str, action: Action) -> Adaptive {
        snug(self.next(target, label, action), label, Fit::Forward)
    }

    /// A primary that waits. VoiceOver finds it in its place, dimmed, with
    /// the reason the water shows.
    fn waiting(&self, target: Target, label: &'static str, reason: &'static str) -> Adaptive {
        let marker = self
            .choices
            .accessibility
            .map(|frame| frame.marker(target, label.to_owned(), Some(reason.to_owned())));
        let button = disabled_primary(target.identifier(), label)
            .relative()
            .children(marker);
        snug(button, label, Fit::Forward)
    }

    /// Attaches the click and the VoiceOver action. While Settings holds
    /// the guide, the runtime refuses every step, so the control is drawn
    /// disabled by its builder and its node reads as dimmed.
    fn bind(
        &self,
        control: Button,
        target: Target,
        label: impl Into<String>,
        action: Action,
    ) -> Button {
        self.bind_as(control, target, label, action, ControlState::button())
    }

    fn bind_as(
        &self,
        control: Button,
        target: Target,
        label: impl Into<String>,
        action: Action,
        state: ControlState,
    ) -> Button {
        self.bind_when(!self.choices.held, control, target, label, action, state)
    }

    /// The same for a control that may have to wait for something else too.
    fn bind_when(
        &self,
        ready: bool,
        control: Button,
        target: Target,
        label: impl Into<String>,
        action: Action,
        state: ControlState,
    ) -> Button {
        let send = self.view.send.clone();
        control
            .relative()
            .when(ready, |control| {
                control.on_click(move |press, _, _| {
                    if meant(press) {
                        let _ = send.send(Message::Welcome(action));
                    }
                })
            })
            .when_some(self.choices.accessibility, |control, frame| {
                control.child(frame.welcome_marker_with_state(
                    target,
                    label.into(),
                    ready.then_some(action),
                    state.enabled(ready),
                ))
            })
    }

    /// One place where speech can become text. `chosen` marks the current one.
    fn place_row(
        &self,
        id: &'static str,
        title: &'static str,
        detail: SharedString,
        chosen: bool,
    ) -> Button {
        let held = self.choices.held || self.choices.prep.local_speech_busy();
        kit::choice_row(self.theme, id, Mark::Radio, chosen, held)
            .child(page::row_words(page::row_text(title, Some(detail))))
            .child(page::row_bounds())
    }

    /// The choice in use as a row that is not a control itself. `change`
    /// inside it is the way to another one. A `tall` one says more than its
    /// name and detail.
    fn chosen_row(
        &self,
        id: &'static str,
        words: Div,
        spoken: &str,
        change: Option<Button>,
        tall: bool,
    ) -> Button {
        // The mark says it to the eye only.
        let spoken = format!("{spoken} · {}", self.tr("Selected", "Выбрано"));
        let row = match tall {
            true => kit::tall_choice_row,
            false => kit::choice_row,
        };
        row(self.theme, id, Mark::Radio, true, self.choices.held)
            .cursor_default()
            .tab_stop(false)
            .relative()
            .children(self.marker(Target::WelcomeChoices, spoken))
            .child(page::chosen_words(words, change))
            .child(page::row_bounds())
    }

    /// One plain sentence with its VoiceOver element.
    fn sentence(&self, target: Target, copy: impl Into<SharedString>) -> Div {
        let copy = copy.into();
        page::sentence(copy.clone())
            .relative()
            .children(self.marker(target, copy))
    }

    /// A problem with its fix and its VoiceOver element.
    fn trouble(
        &self,
        target: Target,
        tone: Tone,
        copy: impl Into<SharedString>,
        fix: Option<Button>,
    ) -> Div {
        let copy = copy.into();
        page::trouble(tone, copy.clone(), fix.map(IntoElement::into_any_element))
            .relative()
            .children(self.marker(target, copy))
    }

    fn reload(&self, place: &'static str) -> Option<Button> {
        self.view
            .reload_button(place, self.language, self.choices.accessibility)
    }

    /// First light: the promise in the sky, the picture of a call along the
    /// water, and one way on. The landscape draws the picture; this page
    /// keeps clear of it.
    fn welcome(&self, frame: Stateful<Div>, notice: Option<Div>) -> Stateful<Div> {
        let theme = self.theme;
        let p = theme.palette;
        // The segments read as radio buttons with their selection, so the
        // name is only the language. While Settings holds the guide they
        // wait, dimmed, as the runtime refuses the change.
        let held = self.choices.held;
        let segment = |target: Target, label: &'static str, language| {
            let selected = language == self.language;
            self.bind_as(
                kit::segment_state(theme, target.identifier(), label, selected, held),
                target,
                label,
                Action::SetLanguage(language),
                ControlState::option(selected, true),
            )
        };
        let languages = kit::segmented(theme)
            .child(segment(
                Target::WelcomeEnglish,
                "English",
                MeetingLanguage::English,
            ))
            .child(segment(
                Target::WelcomeRussian,
                "Русский",
                MeetingLanguage::Russian,
            ));
        let title = SharedString::from(self.tr("Welcome to Freely.", "Добро пожаловать в Freely."));
        let title_marker = self.marker(Target::WelcomeTitle, title.clone());
        let promise = self.tr(
            "Both sides of your call, written down as you talk.\nAnd an answer when you want one.",
            "Обе стороны разговора сразу в тексте.\nА когда нужен ответ, Freely его предложит.",
        );
        let promise = page::paragraph(
            promise,
            type_size::reading(),
            type_size::reading_line(),
            p.ink,
        )
        .relative()
        .children(self.marker(Target::WelcomeCapture, promise))
        .max_w(rems(28.));
        let privacy = self.tr(
            "Your audio stays on this Mac unless you say otherwise.",
            "Звук остаётся на этом Mac, если вы сами не решите иначе.",
        );
        let privacy = page::note(Icon::Shield, privacy)
            .relative()
            .children(self.marker(Target::WelcomeData, privacy));
        // The keys the host registered, which may be rebound, taken by
        // another app or off; without working keys only the menu bar is
        // named. VoiceOver reads the line as written, then whether the keys
        // work now.
        let toggle = ToggleHint::of(self.view.hint_shortcut.toggle);
        let hint = div()
            .relative()
            .flex()
            .flex_wrap()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap_x(px(space::S))
            .pl(px(page::INSET))
            .line_height(rems(1.25))
            .text_color(rgb(p.muted))
            .children(self.progress_marker(Step::Welcome))
            .when_some(self.choices.accessibility, |hint, frame| {
                hint.child(frame.marker(
                    Target::WelcomeToggleShortcut,
                    toggle.welcome_words(self.language),
                    Some(toggle.status(self.language).1.to_owned()),
                ))
            });
        let place = self.tr("Freely lives in the menu bar", "Freely живёт в строке меню");
        let keys = toggle.keys().map(|keys| {
            div()
                .flex()
                .items_center()
                .gap(px(space::S))
                .child(kit::keycap(theme, keys.to_owned()))
                .children(toggle.welcome_tail(self.language))
        });
        // While Settings holds the guide, the water says so instead.
        let waiting = settings_wait(self.choices.prep, self.view).map(|reason| {
            page::stack()
                .relative()
                .children(self.marker(Target::PreparationStatus, reason))
                .child(reason)
        });
        let show_settings =
            show_settings_button(self.choices.prep, self.view, self.choices.accessibility);
        let start = self
            .next(
                Target::WelcomeLocal,
                self.step.next(self.russian()),
                Action::SetUpAudio,
            )
            .min_w(scaled_length(160.));
        frame.child(adaptive(move |room, window| {
            let size = window.viewport_size();
            let scale = room.scale;
            let large = scale > 1.3;
            let water = horizon::footer_height(scale) + horizon::WELCOME_WATER;
            let sky = f32::from(size.height) - water;
            // Words end above the tallest bar of the picture.
            let hills = (0.24 * sky).min(92.);
            let clear = if large { hills } else { hills + space::M };
            let width = f32::from(size.width) - 2. * (PANEL_INSET + page::INSET);
            // A short panel puts the title and the languages on one line, and
            // large text in a short panel begins with the title.
            let short = room.height < 420. && !large;
            let tiny = room.height < 220.;
            let title = one_line(
                title,
                if short {
                    1.75
                } else if large && room.height < 250. {
                    // The tail of the title still fits above the picture.
                    1.95
                } else {
                    // The CI check of the text size measures this title on a
                    // 1x screen, where it has to grow by well over 1.6 times.
                    type_size::display().0
                },
                1.125,
                if short { width - 186. * scale } else { width },
                window,
            );
            let title = page::stack()
                .relative()
                .min_w_0()
                .children(title_marker)
                .child(title);
            let top = div().flex().items_center().gap(px(space::L));
            let body = div().children(notice.map(notice_above));
            let promise = promise.mt(px(if large { 0. } else { space::XS }));
            let body = if short {
                body.child(top.child(title.flex_1()).child(page::whole(languages)))
                    .child(promise)
            } else if tiny {
                body.child(page::whole(title))
                    .child(top.child(page::whole(languages)).mt(px(space::XS)))
                    .child(promise)
            } else {
                body.child(top.justify_end().child(page::whole(languages)))
                    .child(page::whole(title.mt(px(if large { 0. } else { space::M }))))
                    .child(promise)
            };
            let body = body.child(privacy.mt(px(if short { space::M } else { space::L })));
            let hint = hint
                .text_size(if large {
                    // Two lines beside the button, in Russian too.
                    rems(0.71875)
                } else {
                    type_size::body()
                })
                .map(|hint| match waiting {
                    Some(waiting) => hint.child(waiting),
                    // Too little water for a hint; the button keeps its room.
                    None if room.width < 300. => hint,
                    None => hint.child(place).children(keys),
                });
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                // As in Water, the page reaches through the panel's inset.
                .mb(px(-PANEL_INSET))
                .child(page::list(
                    ("onboarding-page", SetupPage::Welcome as usize),
                    body,
                ))
                .child(div().flex_none().h(px(clear + horizon::WELCOME_WATER)))
                .child(
                    kit::footer(scale, 0.)
                        .gap(px(space::M))
                        .child(hint)
                        .children(show_settings)
                        .child(start),
                )
        }))
    }

    /// Back to Review when Review sent the user here to fix this step.
    fn forward_label(&self, label: &'static str) -> &'static str {
        if self.choices.prep.review_detour.is_some() {
            self.tr("Back to review", "Вернуться к проверке")
        } else {
            label
        }
    }

    fn audio(&self, action: Option<PrimaryAction>) -> Page {
        let title = setup::audio_question(self.language);
        let (body, sides) = setup::audio_choices(&self.choices);
        let label = self.forward_label(Step::Audio.next(self.language == MeetingLanguage::Russian));
        let (primary, reason) = match action {
            Some(PrimaryAction::Welcome(Action::ConfirmAudio)) => {
                let action = Action::ConfirmAudio;
                (self.onward(Target::WelcomeAudioNext, label, action), None)
            }
            _ => {
                let reason = setup::audio_reason(self.choices.prep);
                let primary = self.waiting(Target::WelcomeAudioNext, label, reason);
                (primary, Some(reason.into()))
            }
        };
        Page {
            sides: Some(sides),
            reason,
            ..Page::new(title, body, primary)
        }
    }

    fn models(&self) -> Page {
        let done = self.tr("Done", "Готово");
        Page::new(
            self.tr("Choose a speech model", "Выберите модель речи"),
            div()
                .gap(px(space::L))
                .child(page::explained(
                    self.sentence(
                        Target::WelcomeCapture,
                        self.tr(
                            "They all run on this Mac and work offline.",
                            "Все они работают на этом Mac, интернет не нужен.",
                        ),
                    ),
                    page::rows().child(speech::local_speech_options(&self.choices, self.view)),
                    space::L,
                ))
                .children(speech::speech_language(&self.choices, self.view)),
            snug(
                self.bind(
                    finish(Target::WelcomeBack.identifier(), done, self.choices.held),
                    Target::WelcomeBack,
                    done,
                    Action::Back(SetupPage::Models),
                ),
                done,
                Fit::Primary,
            ),
        )
    }

    /// The two places where speech can become text. This Mac is the choice
    /// until the user connects a service.
    fn speech(&self, action: Option<PrimaryAction>) -> Page {
        let title = setup::speech_question(self.language);
        let prep = self.choices.prep;
        let label = self.forward_label(self.tr("Continue to AI answers", "Перейти к ответам ИИ"));
        let places = if self.view.cloud_speech.saved.is_some() {
            self.cloud_speech()
        } else {
            self.local_speech()
        };
        let body = div()
            .gap(px(space::L))
            .child(places)
            .children(speech::speech_language(&self.choices, self.view));
        // A running download offers Cancel beside the way on. Only Start
        // waits for the model, on Review.
        let cancel = self
            .view
            .model_control(self.choices.origin)
            .filter(|control| control.action == ModelAction::Cancel)
            .and_then(|_| self.model_action(ActionSize::Regular));
        let mut page = Page::new(
            title,
            body,
            match action {
                Some(PrimaryAction::Welcome(Action::ConfirmSpeech)) => {
                    self.onward(Target::WelcomeSpeechNext, label, Action::ConfirmSpeech)
                }
                _ => self.waiting(
                    Target::WelcomeSpeechNext,
                    label,
                    speech_reason(prep, self.view),
                ),
            },
        );
        match action {
            Some(PrimaryAction::Welcome(_)) => {
                page.promise = cancel.is_some().then(|| {
                    self.tr(
                        "The download goes on by itself",
                        "Загрузка продолжится сама",
                    )
                });
            }
            Some(PrimaryAction::Model(_)) => page.primary = self.model_action(ActionSize::Primary),
            _ => page.reason = Some(speech_reason(prep, self.view).into()),
        }
        page.others.extend(cancel);
        page
    }

    fn model_action(&self, size: ActionSize) -> Option<Adaptive> {
        let origin = self.choices.origin;
        let label =
            speech::model_action_label(self.view.model_control(origin)?.action, self.language);
        let button = model_action_button(
            self.view,
            origin,
            self.choices.accessibility,
            self.language,
            size,
        )?;
        let beside = if size == ActionSize::Primary {
            Fit::Forward
        } else {
            Fit::Secondary
        };
        Some(snug(button, label, beside))
    }

    /// A model on this Mac is chosen: which one, how its download is going
    /// and the way to another, then the cloud as the other place.
    fn local_speech(&self) -> Div {
        let prep = self.choices.prep;
        let busy = prep.local_speech_busy();
        let name = speech::local_model_name(prep);
        let mut detail = vec![name.to_owned()];
        if name == "Parakeet" {
            detail.insert(0, self.tr("Recommended", "Рекомендуется").to_owned());
            detail.push(speech::parakeet_languages(self.language).to_owned());
        }
        detail.extend(
            prep.model
                .as_ref()
                .filter(|_| !speech::status_names_size(prep))
                .and_then(|model| model.info.as_ref())
                .map(|info| speech::size_label(info.total_bytes, self.language)),
        );
        detail.push(
            self.tr("works offline", "работает без интернета")
                .to_owned(),
        );
        let detail = detail.join(" · ");
        let title = setup::local_title(self.language);
        let spoken = format!("{title} · {detail}");
        let words = speech::selection_status(prep, false);
        let settling = words.clone().filter(|_| {
            matches!(
                prep.local_speech_status,
                super::LocalSpeechStatus::Saving(_)
            )
        });
        let status = match &prep.model {
            _ if settling.is_some() => {
                let copy = settling.clone().unwrap_or_default();
                div()
                    .relative()
                    .children(self.marker(Target::LocalSpeechModelStatus, copy.clone()))
                    .child(page::working("model-activity", copy))
            }
            Some(model) => div()
                .relative()
                .children(speech::model_marker(
                    model,
                    self.language,
                    self.choices.accessibility,
                ))
                .when(!matches!(model.state, ModelState::Ready), |status| {
                    status.child(speech::model_progress(model, self.language))
                }),
            None => {
                let copy = self.tr("Checking the speech model…", "Проверяем модель речи…");
                div()
                    .relative()
                    .children(self.marker(Target::LocalSpeechModelStatus, copy))
                    .child(page::working("model-activity", copy))
            }
        };
        // A choice that was not saved is about the whole step, so it stands
        // above the places, like the recovery on the other steps.
        let notice = words.filter(|_| settling.is_none()).map(|notice| {
            // Only the model choice's own reload gets the button here; a
            // Whisper language reload reports beside its control.
            let reload = matches!(prep.local_speech_status, super::LocalSpeechStatus::Reload)
                .then(|| self.reload("guide-speech-model"))
                .flatten();
            self.trouble(Target::WelcomeData, Tone::Warning, notice, reload)
        });
        let state = prep.model.as_ref().map(|model| &model.state);
        let tall = settling.is_some() || !matches!(state, Some(ModelState::Ready));
        let more = page::stack()
            .when(tall, |more| more.pt(px(space::S)).pb(px(space::XS)))
            .child(status);
        // The row says what is chosen; the quiet button inside it is the way
        // to another model. While a choice is saved the ways out wait where
        // they are, so nothing moves.
        let ready = !busy && !self.choices.held;
        let label = self.tr("Choose another model", "Выбрать другую модель");
        let another = self.bind_when(
            ready,
            kit::button(Target::WelcomeModels.identifier(), label)
                .role(kit::Role::Quiet)
                .size(kit::Size::Small)
                .trailing(Icon::ChevronRight)
                .disabled(!ready)
                .build(self.theme),
            Target::WelcomeModels,
            label,
            Action::ChooseModel,
            ControlState::button(),
        );
        let words = page::row_text(title, Some(detail.into())).child(more);
        let chosen = self.chosen_row("speech-on-this-mac", words, &spoken, Some(another), tall);
        let cloud = self.place_row(
            Target::WelcomeCloud.identifier(),
            setup::cloud_title(self.language),
            setup::cloud_detail(self.language).into(),
            false,
        );
        page::stack().gap(px(space::L)).children(notice).child(
            page::rows()
                .gap(px(space::S))
                .child(chosen)
                .child(self.bind_when(
                    ready,
                    page::opens(cloud),
                    Target::WelcomeCloud,
                    setup::cloud_title(self.language),
                    Action::CloudSpeech,
                    ControlState::button(),
                )),
        )
    }

    /// A service is connected: it stands first, and this Mac is one press
    /// away.
    fn cloud_speech(&self) -> Div {
        let cloud = &self.view.cloud_speech;
        let ready = !self.choices.held && !self.choices.prep.local_speech_busy();
        let summary = cloud
            .saved
            .as_ref()
            .map(|saved| cloud_speech_ui::summary(saved, self.language))
            .unwrap_or_default();
        let status = if cloud.needs_reload() {
            self.trouble(
                Target::LocalSpeechModelStatus,
                Tone::Warning,
                self.view.reload_copy(self.language),
                self.reload("guide-speech"),
            )
        } else if cloud.invalid_saved_route() {
            self.trouble(
                Target::LocalSpeechModelStatus,
                Tone::Danger,
                self.tr(
                    "The service refused the saved key. Open it to connect again, or use this Mac instead.",
                    "Сервис отклонил сохранённый ключ. Откройте его, чтобы подключить заново, или выберите этот Mac.",
                ),
                None,
            )
        } else {
            self.sentence(
                Target::LocalSpeechModelStatus,
                self.tr(
                    "You approve sending the audio before each meeting.",
                    "Отправку звука вы подтверждаете перед каждой встречей.",
                ),
            )
        };
        let title = setup::cloud_title(self.language);
        let service = self
            .place_row(
                Target::WelcomeCloud.identifier(),
                title,
                summary.clone().into(),
                true,
            )
            .children(self.marker(Target::WelcomeChoices, format!("{title} · {summary}")));
        let local = self.place_row(
            Target::WelcomeModels.identifier(),
            setup::local_title(self.language),
            self.tr(
                "The audio never leaves it, and it works offline",
                "Звук никуда не уходит, интернет не нужен",
            )
            .into(),
            false,
        );
        div()
            .flex()
            .flex_col()
            .gap(px(space::L))
            .child(status)
            .child(
                page::rows()
                    .gap(px(space::S))
                    .child(self.bind_when(
                        ready,
                        page::opens(service),
                        Target::WelcomeCloud,
                        title,
                        Action::CloudSpeech,
                        ControlState::radio(true),
                    ))
                    .child(self.bind_when(
                        ready,
                        page::opens(local),
                        Target::WelcomeModels,
                        setup::local_title(self.language),
                        Action::UseLocalSpeech,
                        ControlState::radio(false),
                    )),
            )
    }

    fn answers(&self, action: Option<PrimaryAction>) -> Page {
        let picker = self.choices.prep.page == SetupPage::AnswerConnections;
        let connection = connection(self.view);
        let title = if picker {
            self.tr("Which AI should answer?", "Какой ИИ будет отвечать?")
        } else if connection.is_some() {
            self.tr("Use this AI?", "Использовать этот ИИ?")
        } else {
            setup::answers_question(self.language)
        };
        let mut body = div().gap(px(space::L));
        // Recovery comes before anything else on the page.
        if connection.is_none() && self.view.answer_access_denied() {
            body = body.child(self.trouble(
                Target::WelcomeChoices,
                Tone::Danger,
                super::reconnect_guidance(self.language),
                None,
            ));
        } else if connection.is_none() && self.view.answer_settings_require_reload() {
            body = body.child(self.trouble(
                Target::WelcomeChoices,
                Tone::Warning,
                self.tr(
                    "Refresh settings to load the saved connection, or continue without AI.",
                    "Обновите настройки, чтобы загрузить подключение, или продолжите без ИИ.",
                ),
                self.reload("guide-answers"),
            ));
        } else if connection.is_none() && !picker {
            body = body.child(self.sentence(
                Target::WelcomeCapture,
                self.tr(
                    "AI answers are optional. You can connect AI later in Settings.",
                    "Они нужны не всем. Подключить ИИ можно и позже в настройках.",
                ),
            ));
        }
        if let Some(connection) = &connection {
            let words = format!("{} · {}", connection.model, connection.recipient());
            let change = (!picker).then(|| {
                let label = self.tr("Change connection", "Изменить подключение");
                self.bind(
                    kit::button(Target::WelcomeConnect.identifier(), label)
                        .role(kit::Role::Quiet)
                        .size(kit::Size::Small)
                        .trailing(Icon::ChevronRight)
                        .disabled(self.choices.held)
                        .build(self.theme),
                    Target::WelcomeConnect,
                    label,
                    Action::ConnectAi,
                )
            });
            body = body.child(page::rows().child(self.chosen_row(
                "saved-connection",
                page::row_text(
                    connection.model.clone(),
                    Some(connection.recipient().into()),
                ),
                &words,
                change,
                false,
            )));
        }
        let offered = connection.is_none() && !picker;
        body = body.when(offered, |body| body.child(self.offers()));
        // Each row of the picker already names who receives the text.
        if connection.is_some() || offered {
            body = body.child(self.sentence(
                Target::WelcomeData,
                setup::sharing(connection.as_ref(), self.language),
            ));
        }
        if picker {
            let heading = connection.is_some().then(|| {
                page::heading(page::row_title(
                    self.tr("Or connect another", "Или подключите другой"),
                ))
            });
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(space::S))
                    .children(heading)
                    .child(
                        page::choices().children(setup::providers(self.language).map(|provider| {
                            let row = kit::choice_row(
                                self.theme,
                                provider.target.identifier(),
                                Mark::Disclosure,
                                false,
                                self.choices.held,
                            )
                            .child(
                                icon_sized(provider.glyph, rems(1.))
                                    .flex_none()
                                    .text_color(rgb(self.theme.palette.muted)),
                            )
                            .child(page::row_text(provider.title, Some(provider.detail.into())));
                            self.bind(
                                page::opens(row),
                                provider.target,
                                provider.title,
                                Action::Provider(provider.editor),
                            )
                        })),
                    ),
            );
        }
        let later = self.tr("Not now", "Не сейчас");
        let transcription_only = snug(
            self.bind(
                secondary(
                    Target::WelcomeTranscribe.identifier(),
                    later,
                    self.choices.held,
                ),
                Target::WelcomeTranscribe,
                later,
                Action::TranscriptionOnly,
            ),
            later,
            Fit::Secondary,
        );
        let reload_first =
            !picker && action.is_none() && self.view.answer_settings_require_reload();
        let reload_reason = self.tr("Refresh settings first", "Сначала обновите настройки");
        let primary = match action {
            Some(PrimaryAction::Welcome(Action::UseAi)) => Some(self.onward(
                Target::WelcomeContinue,
                self.tr("Use this AI", "Использовать"),
                Action::UseAi,
            )),
            _ if reload_first => Some(self.waiting(
                Target::WelcomeContinue,
                self.tr("Use this AI", "Использовать"),
                reload_reason,
            )),
            Some(PrimaryAction::Welcome(Action::ConnectAi)) => Some(self.onward(
                Target::WelcomeConnect,
                if self.view.answer_access_denied() {
                    self.tr("Reconnect AI", "Подключить заново")
                } else {
                    self.tr("Connect AI", "Подключить ИИ")
                },
                Action::ConnectAi,
            )),
            _ => None,
        };
        Page {
            title,
            body,
            sides: None,
            primary,
            reason: reload_first.then(|| reload_reason.into()),
            promise: None,
            others: vec![transcription_only],
        }
    }

    /// What AI adds to a call, in the words of the moments it helps with.
    fn offers(&self) -> Div {
        let p = self.theme.palette;
        let offer = |glyph: Icon, copy: &'static str| {
            div()
                .flex()
                .items_center()
                .gap(px(space::L))
                .child(
                    icon_sized(glyph, rems(1.25))
                        .flex_none()
                        .text_color(rgb(p.insight)),
                )
                .child(
                    page::paragraph(copy, type_size::reading(), type_size::reading_line(), p.ink)
                        .flex_1()
                        .min_w_0(),
                )
        };
        div()
            .flex()
            .flex_col()
            .gap(px(space::M))
            .py(px(space::S))
            .child(offer(
                Icon::Say,
                self.tr(
                    "A reply you can say out loud, right when you need it",
                    "Готовая реплика как раз тогда, когда она нужна",
                ),
            ))
            .child(offer(
                Icon::Clarify,
                self.tr(
                    "A question to ask when something is unclear",
                    "Уточняющий вопрос, если что-то непонятно",
                ),
            ))
            .child(offer(
                Icon::Summary,
                self.tr(
                    "The last few minutes in short, if you lost the thread",
                    "Коротко о последних минутах, если вы отвлеклись",
                ),
            ))
    }

    fn review(&self) -> Page {
        let prep = self.choices.prep;
        let view = self.view;
        let start = view.can_request_start();
        let title = if start {
            self.tr(
                "Ready for your first meeting",
                "Всё готово к первой встрече",
            )
        } else {
            self.tr("Almost ready", "Почти готово")
        };
        let summary = Summary::new(prep, view);
        let change = self.tr("Change", "Изменить");
        let row = |target: Target, action, row: &SummaryRow, fix| {
            let held = self.choices.held;
            let area = self.bind_as(
                page::row_area(target.identifier(), held),
                target,
                row.shown.spoken(),
                action,
                ControlState::button().help(change),
            );
            row.draw(area, fix, self.choices.accessibility)
        };
        let fix = |section, row: &SummaryRow| setup::fix(&self.choices, view, section, row);
        let rows = [
            row(
                Target::WelcomeReviewAudio,
                Action::ReviewAudio,
                &summary.audio,
                fix(Section::Audio, &summary.audio),
            ),
            row(
                Target::WelcomeReviewSpeech,
                Action::ReviewSpeech,
                &summary.speech,
                fix(Section::Speech, &summary.speech),
            ),
            row(
                Target::WelcomeReviewAnswers,
                Action::ReviewAnswers,
                &summary.answers,
                fix(Section::Answers, &summary.answers),
            ),
            // Without AI answers the page itself says what the notes are for.
            row(
                Target::WelcomeReviewNotes,
                Action::ReviewNotes,
                &summary.notes,
                setup::notes_fix(&self.choices, view),
            ),
        ];
        let access = permission_note(prep, true);
        let body = div()
            .gap(px(space::L))
            .child(setup::row_list(&summary, rows, self.choices.accessibility))
            .children(access.map(|copy| {
                page::note(Icon::Shield, copy)
                    .relative()
                    .children(self.marker(Target::WelcomeData, copy))
            }));
        Page {
            title,
            body,
            sides: None,
            primary: Some(start_button(prep, view, self.choices.accessibility)),
            reason: (!start).then(|| SharedString::from(setup::start_status(prep, view))),
            promise: None,
            // While Settings is open, the way back to it sits beside Start.
            others: show_settings_button(prep, view, self.choices.accessibility)
                .into_iter()
                .collect(),
        }
    }
}

/// Why a guide step before Review waits: the Settings window holds the
/// choices the guide shares with it, so no step can act until it closes.
/// Review says so through Start's reason instead.
pub(super) fn settings_wait(prep: &Preparation, view: &PanelView) -> Option<&'static str> {
    (view.settings_hold_setup() && !prep.submitting && prep.page != SetupPage::Ready).then(|| {
        text(
            prep.choices.interface_language,
            "Close Settings to continue",
            "Закройте настройки, чтобы продолжить",
        )
    })
}

/// Why Continue is unavailable on the Transcription step, as one short
/// instruction beside the disabled button.
pub(super) fn speech_reason(prep: &Preparation, view: &PanelView) -> &'static str {
    let tr = |english, russian| text(prep.choices.interface_language, english, russian);
    let cloud = &view.cloud_speech;
    if cloud.saved.is_some() {
        return if cloud.invalid_saved_route() {
            tr(
                "Reconnect the speech service first",
                "Сначала заново подключите сервис расшифровки",
            )
        } else if cloud.needs_reload() {
            tr("Refresh settings first", "Сначала обновите настройки")
        } else {
            tr("Saving…", "Сохраняем…")
        };
    }
    // A choice whose save Freely could not confirm waits for a reload, not
    // for a save that is still running.
    if prep.local_speech_needs_reload() {
        return tr("Refresh settings first", "Сначала обновите настройки");
    }
    match prep.model.as_ref().map(|model| &model.state) {
        Some(ModelState::Downloading | ModelState::Progress(_)) => tr(
            "Available after the download",
            "Станет доступно после загрузки",
        ),
        Some(ModelState::Checking) | None => {
            tr("Checking the speech model…", "Проверяем модель речи…")
        }
        Some(ModelState::Cancelling) => tr("Stopping the download…", "Останавливаем загрузку…"),
        _ if prep.local_speech_busy() || cloud.blocks_start() => tr("Saving…", "Сохраняем…"),
        Some(ModelState::Missing | ModelState::Cancelled | ModelState::Failed(_)) => tr(
            "Download the speech model first",
            "Сначала загрузите модель речи",
        ),
        // The engine or the saved model is unavailable: only another
        // model helps.
        _ => tr(
            "Choose another speech model first",
            "Сначала выберите другую модель речи",
        ),
    }
}

/// What macOS asks for and which answer lets Freely listen, `before` the
/// start or while it runs. The meeting helper owns macOS authorization, so
/// the panel can neither request nor promise access on its behalf.
pub(super) fn permission_note(prep: &Preparation, before: bool) -> Option<&'static str> {
    let tr = |english, russian| text(prep.choices.interface_language, english, russian);
    let microphone = prep.choices.microphone != MeetingMicrophone::Off;
    let meeting = prep.choices.system_audio != MeetingSystemAudio::Off;
    // macOS has one permission for the screen and the sound; its name would
    // otherwise look like Freely watches the screen.
    match (microphone, meeting, before) {
        (false, false, _) => None,
        (true, false, true) => Some(tr(
            "When you start, macOS asks about the microphone. Choose Allow.",
            "При запуске macOS спросит о микрофоне. Нажмите «Разрешить».",
        )),
        (true, false, false) => Some(tr(
            "If macOS asks about the microphone, choose Allow.",
            "Если macOS спросит о микрофоне, нажмите «Разрешить».",
        )),
        (false, true, true) => Some(tr(
            "When you start, macOS asks about screen and system audio recording. Choose Allow. macOS asks for both together, but Freely only listens to the sound.",
            "При запуске macOS спросит о записи экрана и системного звука. Нажмите «Разрешить». Экран и звук macOS спрашивает вместе, но Freely только слушает звук.",
        )),
        (true, true, true) => Some(tr(
            "When you start, macOS asks about the microphone and about screen and system audio recording. Choose Allow. macOS asks for the screen and the sound together, but Freely only listens to the sound.",
            "При запуске macOS спросит о микрофоне и о записи экрана и системного звука. Нажмите «Разрешить». Экран и звук macOS спрашивает вместе, но Freely только слушает звук.",
        )),
        (_, true, false) => Some(tr(
            "If macOS asks about screen and system audio recording, choose Allow. Freely only listens to the sound.",
            "Если macOS спросит о записи экрана и системного звука, нажмите «Разрешить». Freely только слушает звук.",
        )),
    }
}

/// What the chosen sources will hear, in one sentence with real names. A
/// source that is missing says so in its own column, and the water says that
/// one has to be chosen.
pub(super) fn audio_guidance(prep: &Preparation) -> String {
    let language = prep.choices.interface_language;
    let tr = |en: &'static str, ru: &'static str| text(language, en, ru).to_owned();
    let microphone = prep.choices.microphone != MeetingMicrophone::Off;
    if !prep.selected_audio_available() {
        return tr(
            "Your microphone, the app your call is in, or both.",
            "Ваш микрофон, приложение звонка или оба.",
        );
    }
    let app = match &prep.choices.system_audio {
        MeetingSystemAudio::Off => {
            return tr(
                "Only you so far. Choose your call's app for the others.",
                "Слышно только вас. Выберите приложение звонка.",
            )
        }
        MeetingSystemAudio::AllSystemAudio if microphone => {
            return tr(
                "Freely will hear your microphone and everything this Mac plays, including notifications.",
                "Freely услышит ваш микрофон и всё, что воспроизводит этот Mac, включая уведомления.",
            )
        }
        MeetingSystemAudio::AllSystemAudio => {
            return tr(
                "Freely will hear everything this Mac plays, including notifications, but not you.",
                "Freely услышит всё, что воспроизводит этот Mac, включая уведомления, но не вас.",
            )
        }
        MeetingSystemAudio::Application { bundle_id } => prep.inventory.app_name(bundle_id),
    };
    match (language, microphone) {
        (MeetingLanguage::English, true) => format!("Freely will hear your microphone and {app}."),
        (MeetingLanguage::Russian, true) => format!("Freely услышит ваш микрофон и {app}."),
        (MeetingLanguage::English, false) => format!("Freely will hear only {app}, not you."),
        (MeetingLanguage::Russian, false) => format!("Freely услышит только {app}, но не вас."),
    }
}
