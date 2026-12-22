//! Ask about screen as pages of the meeting: choose what to show, see the
//! picture and who gets it, and send it with the question. A part of a
//! display and automatic screen context are a step further.
use super::picture::{awaited, region_editor, shown, with_words};
use super::{Action, Expected, Picker, Preview, Region, ScreenPicker};
use crate::appearance::theme;
use crate::native::meeting_accessibility::{ControlState, Frame as AccessibilityFrame, Target};
use crate::preparation::page::{self, Fit, Water};
use crate::view::meeting::sheet::{waiting, Sheet};
use crate::view::{text, PanelView};
use freely_desktop::icons::{icon_sized, Icon};
use freely_desktop::kit::{self, Mark, Role, Size};
use freely_desktop::theme::{space, text as type_scale, Tone};
use freely_mac_host::protocol::{MeetingLanguage, ScreenContextFailure, ScreenContextSource};
use gpui::{div, prelude::*, px, rems, rgb, Context, Div, SharedString, Stateful};

/// The page the picker shows.
#[derive(Clone, Copy)]
pub(super) enum Step<'a> {
    /// macOS does not let Freely see the screen.
    Blocked,
    Choose,
    /// The chosen part is taken again on its own.
    Retake([i32; 4]),
    Check(&'a Preview),
    Part(&'a Preview, &'a Region),
    Automatic(&'a Preview),
}

impl Picker {
    pub(super) fn step(&self) -> Step<'_> {
        match (&self.preview, &self.region) {
            (Some(preview), Some(region)) => Step::Part(preview, region),
            (Some(preview), None) if self.review_automatic => Step::Automatic(preview),
            (Some(preview), None) => Step::Check(preview),
            (None, _) => match self.expected() {
                Some(Expected::Preview {
                    crop: Some(crop), ..
                }) => Step::Retake(*crop),
                Some(Expected::Permission) => Step::Blocked,
                None if self.error == Some(ScreenContextFailure::PermissionRequired) => {
                    Step::Blocked
                }
                _ => Step::Choose,
            },
        }
    }
}

/// "Display 2" for displays. Windows keep their title.
fn source_title(
    sources: &[ScreenContextSource],
    index: usize,
    language: MeetingLanguage,
) -> String {
    let source = &sources[index];
    if !source.is_display {
        return source.label.clone();
    }
    let number = sources[..=index]
        .iter()
        .filter(|source| source.is_display)
        .count();
    format!("{} {number}", text(language, "Display", "Дисплей"))
}

/// What tells a display from another one.
fn source_detail(source: &ScreenContextSource) -> Option<String> {
    match source.display_size_points {
        Some([width, height]) => Some(format!("{width} × {height}")),
        None => source.is_display.then(|| source.label.clone()),
    }
    .filter(|detail| !detail.trim().is_empty())
}

/// A longer name would push the question off its line. The page names the
/// service and its model in full.
const SHORT_NAME: usize = 22;

fn send_question(provider: &str, language: MeetingLanguage) -> String {
    let short = !provider.is_empty() && provider.chars().count() <= SHORT_NAME;
    match (language, short) {
        (MeetingLanguage::Russian, true) => format!("Отправить этот кадр в {provider}?"),
        (MeetingLanguage::Russian, false) => "Отправить этот кадр?".into(),
        (_, true) => format!("Send this picture to {provider}?"),
        (_, false) => "Send this picture?".into(),
    }
}

pub(in crate::view) fn render(
    view: &PanelView,
    language: MeetingLanguage,
    room: f32,
    frame: Option<&AccessibilityFrame>,
    cx: &Context<PanelView>,
) -> Option<Sheet> {
    let state = &view.screen_picker;
    let picker = state.picker.as_ref()?;
    let page = Page {
        view,
        state,
        picker,
        language,
        room,
        frame,
        cx,
    };
    Some(match picker.step() {
        Step::Blocked => page.blocked(),
        Step::Choose => page.choose(),
        Step::Retake([_, _, width, height]) => {
            let size = [width, height].map(|edge| edge.max(1) as u32);
            page.check(size, None)
        }
        Step::Check(preview) => page.check([preview.width, preview.height], Some(preview)),
        Step::Part(preview, region) => page.part(preview, region),
        Step::Automatic(preview) => page.automatic(preview),
    })
}

struct Page<'a> {
    view: &'a PanelView,
    state: &'a ScreenPicker,
    picker: &'a Picker,
    language: MeetingLanguage,
    /// How much of the page shows at once, in points on screen.
    room: f32,
    frame: Option<&'a AccessibilityFrame>,
    cx: &'a Context<'a, PanelView>,
}

impl Page<'_> {
    fn tr(&self, english: &'static str, russian: &'static str) -> &'static str {
        text(self.language, english, russian)
    }

    fn sheet(&self, title: impl Into<SharedString>, says: &str, body: Div, water: Water) -> Sheet {
        let title = title.into();
        let marker = self.frame.map(|frame| {
            frame
                .marker(
                    Target::ScreenNotice,
                    title.to_string(),
                    Some(says.to_owned()),
                )
                .into_any_element()
        });
        Sheet {
            title,
            marker,
            blocked: false,
            scroll: self.state.scroll.clone(),
            body,
            water,
        }
    }

    fn bind(
        &self,
        element: Stateful<Div>,
        id: &'static str,
        label: &str,
        action: Action,
    ) -> Stateful<Div> {
        self.view
            .bind_choice(element, id, label, action, self.frame, self.cx)
    }

    fn water(&self, id: &'static str, action: Action) -> Water {
        let label = self.tr("Back", "Назад");
        Water::default().lead(Some(self.bind(
            page::way_back(id, label, false),
            id,
            label,
            action,
        )))
    }

    /// The page's one action, or why it has to wait.
    fn primary(
        &self,
        id: &'static str,
        label: &'static str,
        action: Action,
        ready: Result<(), Option<&'static str>>,
    ) -> page::Adaptive {
        let button = kit::button(id, label)
            .role(Role::Primary)
            .size(Size::Large)
            .disabled(ready.is_err())
            .build(theme())
            .py(px(space::XS));
        let button = match ready {
            Ok(()) => self.bind(button, id, label, action),
            Err(reason) => waiting(button, id, label, reason, action, self.frame),
        };
        page::snug(button, label, Fit::Primary)
    }

    /// Another way on, beside the primary.
    fn other(&self, id: &'static str, label: &'static str, action: Action) -> page::Adaptive {
        let button = kit::button(id, label).build(theme());
        page::snug(self.bind(button, id, label, action), label, Fit::Secondary)
    }

    fn blocked(&self) -> Sheet {
        let asking = self.picker.pending.is_some();
        let help = self.tr(
            "Turn on Freely in Privacy & Security, under Screen & System Audio Recording. Then come back.",
            "Включите Freely в разделе «Конфиденциальность и безопасность» › «Запись экрана и системного аудио» и вернитесь сюда.",
        );
        let waits = self.tr("Waiting for screen access…", "Ждём доступ к экрану…");
        let body = page::stack()
            .gap(px(space::M))
            .child(page::sentence(help))
            .when(asking, |body| {
                body.child(page::working_note("screen-context-pending", waits))
            });
        let again = self.tr("Check again", "Проверить снова");
        let settings = self.tr("Open System Settings", "Открыть Системные настройки");
        let water =
            self.water("freely-screen-close", Action::Close)
                .other((!asking).then(|| {
                    self.other("freely-screen-permission", again, Action::RequestPermission)
                }))
                .primary(Some(self.primary(
                    "freely-screen-open-privacy",
                    settings,
                    Action::OpenPrivacySettings,
                    Ok(()),
                )));
        let title = self.tr("Freely can't see your screen", "Freely не видит ваш экран");
        Sheet {
            blocked: true,
            ..self.sheet(title, if asking { waits } else { help }, body, water)
        }
    }

    fn choose(&self) -> Sheet {
        let picker = self.picker;
        let looking = matches!(picker.expected(), Some(Expected::Sources));
        let empty = picker.sources.is_empty();
        let checks = self.tr(
            "You'll check the picture before it's sent.",
            "Перед отправкой вы увидите кадр.",
        );
        let words = if let Some(error) = picker.error {
            error_label(error, self.language)
        } else if looking {
            self.tr("Looking for windows and displays…", "Ищем окна и дисплеи…")
        } else if empty {
            self.tr(
                "Nothing is open to show. Open the window you want to ask about, then look again.",
                "Показывать пока нечего. Откройте нужное окно и обновите список.",
            )
        } else {
            checks
        };
        let line = if picker.error.is_some() {
            page::status(Tone::Danger, words)
        } else if looking {
            page::working_note("screen-context-pending", words)
        } else {
            page::sentence(words)
        };
        let rows = page::rows().children(
            picker
                .sources
                .iter()
                .enumerate()
                .map(|(index, source)| self.source(index, source)),
        );
        let refresh = self.tr("Refresh the list", "Обновить список");
        let water = self.water("freely-screen-close", Action::Close);
        let water = if picker.pending.is_some() {
            water
        } else if empty {
            water.primary(Some(self.primary(
                "freely-screen-refresh",
                refresh,
                Action::Refresh,
                Ok(()),
            )))
        } else {
            water.other(Some(self.other(
                "freely-screen-refresh",
                refresh,
                Action::Refresh,
            )))
        };
        self.sheet(
            self.tr("What should your AI see?", "Что показать ИИ?"),
            words,
            page::stack().gap(px(space::S)).child(line).child(rows),
            water,
        )
    }

    /// A window or a display. Pressing it takes its picture.
    fn source(&self, index: usize, source: &ScreenContextSource) -> Stateful<Div> {
        let theme = theme();
        let p = theme.palette;
        let picker = self.picker;
        let taken = matches!(picker.expected(), Some(Expected::Preview { source: id, .. }) if id == &source.id);
        let title = source_title(&picker.sources, index, self.language);
        let detail = if taken {
            Some(self.tr("Taking a picture…", "Делаем снимок…").to_owned())
        } else {
            source_detail(source)
        };
        let kind = if source.is_display {
            None
        } else {
            Some(self.tr("Window", "Окно"))
        };
        let spoken = [Some(title.as_str()), kind, detail.as_deref()]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ");
        let action = Action::Preview(source.id.clone());
        let send = self.view.send.clone();
        let message = action.clone();
        let row = kit::choice_row(
            theme,
            ("screen-source", index),
            Mark::Disclosure,
            false,
            false,
        )
        .relative()
        .child(
            icon_sized(
                if source.is_display {
                    Icon::Screen
                } else {
                    Icon::Document
                },
                rems(1.),
            )
            .flex_none()
            .text_color(rgb(p.muted)),
        )
        .child(
            page::text_lines::cut(1, move || title.clone())
                .flex_1()
                .text_size(type_scale::body())
                .text_color(rgb(p.ink)),
        )
        .children(detail.map(|detail| {
            div()
                .flex_none()
                .text_size(type_scale::body())
                .text_color(rgb(p.muted))
                .child(detail)
        }))
        .when_some(self.frame, |row, frame| {
            row.child(frame.choice_marker_with_state(
                format!("freely-screen-source-{index}"),
                spoken,
                action,
                ControlState::mark(Mark::Disclosure, false).enabled(picker.sources_available()),
            ))
        })
        .on_click(move |_, _, _| {
            let _ = send.send(crate::Message::ScreenContext(message.clone()));
        });
        if taken {
            row.child(kit::spinner(theme, ("screen-source-taken", index)))
                .child(page::row_bounds())
        } else {
            page::opens(row)
        }
    }

    /// What is in the picture, for VoiceOver.
    fn selection(&self, source: Option<&str>, crop: Option<[i32; 4]>) -> String {
        let mut selection = source.map_or_else(String::new, |source| {
            format!(
                "{} · {source}",
                self.tr("Selected source", "Выбранный источник")
            )
        });
        if let Some([x, y, width, height]) = crop {
            selection.push_str(&format!(
                " · {} · {width} × {height} · {x}, {y}",
                self.tr("Display region", "Область дисплея")
            ));
        }
        selection
    }

    /// Where the picture comes from, as a title.
    fn origin(&self, crop: Option<[i32; 4]>) -> Div {
        let source = match self.picker.expected() {
            Some(Expected::Preview { source, .. }) => Some(source),
            _ => self.picker.preview.as_ref().map(|preview| &preview.source),
        };
        let title = source.and_then(|id| {
            let index = self
                .picker
                .sources
                .iter()
                .position(|source| &source.id == id)?;
            Some(source_title(&self.picker.sources, index, self.language))
        });
        let selection = self.selection(title.as_deref(), crop);
        let title = match (title, crop.is_some()) {
            (Some(title), true) => format!("{title}, {}", self.tr("a part", "часть")),
            (Some(title), false) => title,
            (None, _) => String::new(),
        };
        self.spoken(
            name(title),
            Target::ScreenSelection,
            self.tr("Picture", "Кадр"),
            selection,
        )
    }

    fn spoken(&self, element: Div, target: Target, label: &str, value: String) -> Div {
        element.relative().when_some(self.frame, |element, frame| {
            element.child(frame.marker(target, label.into(), Some(value)))
        })
    }

    /// The service and the model that get the picture.
    fn recipient(&self) -> String {
        [&self.picker.route.provider, &self.picker.route.model]
            .into_iter()
            .filter(|name| !name.is_empty())
            .cloned()
            .collect::<Vec<_>>()
            .join(" · ")
    }

    fn check(&self, size: [u32; 2], preview: Option<&Preview>) -> Sheet {
        let picker = self.picker;
        let again = picker.retry.is_some();
        let sending = matches!(picker.expected(), Some(Expected::Sent));
        let recipient = self.recipient();
        let gets = match (self.language, again) {
            (MeetingLanguage::Russian, true) => {
                format!("{recipient} получит его один раз вместе с прежним вопросом.")
            }
            (MeetingLanguage::Russian, false) => {
                format!("{recipient} получит его один раз вместе с вопросом выше.")
            }
            (_, true) => format!("{recipient} gets it once, with the same question as before."),
            (_, false) => format!("{recipient} gets it once, with the question above."),
        };
        let crop = match (preview, picker.expected()) {
            (Some(preview), _) => preview.crop,
            (None, Some(Expected::Preview { crop, .. })) => *crop,
            _ => None,
        };
        let id = preview
            .map(|preview| preview.id.clone())
            .unwrap_or_default();
        let ready = picker.pending.is_none() && preview.is_some();
        let display = preview.is_some_and(|preview| {
            preview.crop.is_none()
                && picker.sources.iter().any(|source| {
                    source.id == preview.source && source.display_size_points.is_some()
                })
        });
        let part = (ready && display).then(|| {
            self.more(
                "freely-screen-choose-region",
                self.tr("Show only a part", "Показать только часть"),
                None,
                Action::ChooseRegion(id.clone()),
            )
        });
        let automatic = (ready && !again).then(|| {
            self.more(
                "freely-screen-review-automatic",
                self.tr("Automatic screen context", "Автоматический контекст экрана"),
                Some(self.tr(
                    "A fresh picture when a question needs it",
                    "Новый кадр, когда он нужен для вопроса",
                )),
                Action::ReviewAutomatic(id.clone()),
            )
        });
        let more = part.into_iter().chain(automatic).collect();
        let words = page::stack()
            .gap(px(space::S))
            .child(self.origin(crop))
            .child(self.spoken(
                page::sentence(gets.clone()),
                Target::ScreenRecipient,
                self.tr("Recipient of the image", "Получатель кадра"),
                recipient,
            ));
        let body = match preview {
            Some(preview) => with_words(size, self.room, shown(preview), words, more),
            None => with_words(size, self.room, awaited, words, more),
        };

        let no_question = !again && !self.view.page.editor.written;
        let (label, action) = if again {
            (
                self.tr("Send and try again", "Отправить и повторить"),
                Action::RetryOnce(id),
            )
        } else {
            (
                self.tr("Send with my question", "Отправить с вопросом"),
                Action::SendOnce(id),
            )
        };
        let (label, says, can) = if sending {
            let label = self.tr("Sending…", "Отправляем…");
            (label, Some(label), Err(None))
        } else if preview.is_none() {
            let words = self.tr("Taking a picture…", "Делаем снимок…");
            (label, Some(words), Err(Some(words)))
        } else if no_question {
            let reason = self.tr("Write a question first", "Сначала напишите вопрос");
            (label, Some(reason), Err(Some(reason)))
        } else {
            (label, None, Ok(()))
        };
        // Words that are still being composed are written, but not a question
        // yet.
        let error = picker
            .error
            .filter(|_| can.is_ok())
            .map(|error| error_label(error, self.language));
        let water = self
            .water(
                "freely-screen-back",
                if sending {
                    Action::Close
                } else {
                    Action::ChooseAnother
                },
            )
            .primary(Some(self.primary(
                "freely-screen-send-once",
                label,
                action,
                can,
            )));
        let water = match error.or(says.filter(|_| no_question && !sending && ready)) {
            Some(reason) => water.reason(reason, None::<Div>),
            None => water,
        };
        self.sheet(
            send_question(&picker.route.provider, self.language),
            error.or(says).unwrap_or(&gets),
            page::stack().child(body),
            water,
        )
    }

    /// A row that leads a step further.
    fn more(
        &self,
        id: &'static str,
        title: &'static str,
        detail: Option<&'static str>,
        action: Action,
    ) -> Stateful<Div> {
        let row = kit::choice_row(theme(), id, Mark::Disclosure, false, false)
            .child(page::row_text(title, detail.map(SharedString::from)));
        page::opens(self.bind(row, id, title, action))
    }

    fn part(&self, preview: &Preview, region: &Region) -> Sheet {
        let [_, _, width, height] = region.rect();
        let help = self.tr(
            "Drag over the picture. Arrow keys move the part, and with Option they resize it. Shift takes bigger steps.",
            "Выделите часть мышью. Стрелки двигают её, а с Option меняют размер. С Shift шаг больше.",
        );
        let points = match self.language {
            MeetingLanguage::Russian => format!("{width} × {height} точек"),
            _ => format!("{width} × {height} points"),
        };
        let words = page::stack()
            .gap(px(space::S))
            .child(self.spoken(
                name(points),
                Target::ScreenSelection,
                self.tr("Picture", "Кадр"),
                region.describe(self.language),
            ))
            .child(page::sentence(help));
        let editor = region_editor(preview, region, self.cx.entity().downgrade());
        let body = with_words(
            [preview.width, preview.height],
            self.room,
            editor,
            words,
            Vec::new(),
        );
        let id = preview.id.clone();
        let crop = region
            .accepted_crop()
            .filter(|_| self.picker.pending.is_none());
        let water = self
            .water(
                "freely-screen-cancel-region",
                Action::CancelRegion(id.clone()),
            )
            .primary(Some(self.primary(
                "freely-screen-preview-region",
                self.tr("Use this part", "Взять эту часть"),
                // No region is ever accepted with an empty crop.
                Action::PreviewRegion {
                    preview: id,
                    crop: crop.unwrap_or_default(),
                },
                crop.map(|_| ()).ok_or(Some(
                    self.tr("Select a part first", "Сначала выделите часть"),
                )),
            )));
        self.sheet(
            self.tr("Which part should it see?", "Какую часть показать?"),
            help,
            page::stack().child(body),
            water,
        )
    }

    fn automatic(&self, preview: &Preview) -> Sheet {
        let turning_on = matches!(self.picker.expected(), Some(Expected::Automatic));
        let recipient = self.recipient();
        let gets = match self.language {
            MeetingLanguage::Russian => format!(
                "Когда вопрос касается экрана, Freely делает новый кадр и отправляет его в {recipient}. Это относится и к автоматическим ответам, если они включены."
            ),
            _ => format!(
                "When a question is about the screen, Freely takes a fresh picture and sends it to {recipient}. Automatic answers do this too, if they are on."
            ),
        };
        let ends = self.tr(
            "You can turn it off at any time. Hiding Freely turns it off too.",
            "Отключить можно в любой момент. Если скрыть Freely, контекст тоже отключится.",
        );
        let words = page::stack()
            .gap(px(space::M))
            .child(self.origin(preview.crop))
            .child(self.spoken(
                page::sentence(gets.clone()),
                Target::ScreenRecipient,
                self.tr("Recipient of the image", "Получатель кадра"),
                recipient,
            ))
            .child(page::sentence(ends));
        let body = with_words(
            [preview.width, preview.height],
            self.room,
            shown(preview),
            words,
            Vec::new(),
        );
        let label = if turning_on {
            self.tr("Turning on…", "Включаем…")
        } else {
            self.tr("Turn on for this meeting", "Включить на эту встречу")
        };
        let (back, action) = if turning_on {
            ("freely-screen-close", Action::Close)
        } else {
            (
                "freely-screen-cancel-automatic",
                Action::CancelAutomaticReview,
            )
        };
        let water = self.water(back, action).primary(Some(self.primary(
            "freely-screen-enable-automatic",
            label,
            Action::EnableAutomatic(preview.id.clone()),
            if turning_on { Err(None) } else { Ok(()) },
        )));
        self.sheet(
            self.tr(
                "Turn on automatic screen context?",
                "Включить автоматический контекст экрана?",
            ),
            &format!("{gets} {ends}"),
            page::stack().child(body),
            water,
        )
    }
}

/// What the picture is, as the title of the words about it.
fn name(title: impl Into<SharedString>) -> Div {
    let title = title.into();
    page::text_lines::cut(2, move || title.clone())
        .text_size(type_scale::heading())
        .line_height(rems(1.25))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(rgb(theme().palette.ink))
}

fn error_label(error: ScreenContextFailure, language: MeetingLanguage) -> &'static str {
    let tr = |english, russian| text(language, english, russian);
    match error {
        ScreenContextFailure::Unavailable => tr(
            "The picture couldn't be taken or sent. Try again.",
            "Не удалось сделать или отправить кадр. Попробуйте ещё раз.",
        ),
        ScreenContextFailure::PermissionRequired => tr(
            "Freely needs access to your screen.",
            "Freely нужен доступ к экрану.",
        ),
        ScreenContextFailure::SourceUnavailable => tr(
            "That window or display is gone. Choose another one.",
            "Этого окна или дисплея больше нет. Выберите другое.",
        ),
        ScreenContextFailure::PreviewTooLarge => tr(
            "This picture is too large to send. Choose something smaller.",
            "Кадр слишком большой. Выберите что-нибудь поменьше.",
        ),
        ScreenContextFailure::Stale => tr(
            "The picture is out of date and wasn't sent. Choose again.",
            "Кадр устарел и не отправлен. Выберите снова.",
        ),
        ScreenContextFailure::EmptyQuestion => tr(
            "Finish writing your question first.",
            "Сначала допишите вопрос.",
        ),
    }
}
