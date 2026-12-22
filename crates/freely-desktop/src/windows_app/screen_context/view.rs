//! Ask about screen as pages of the meeting. Windows shows its own list of
//! windows and displays. Then the person sees the picture and who gets it,
//! and sends it with the question. A part of it and automatic screen context
//! are a step further.
use super::picture::{awaited, editor, shown, with_words, LEAST};
use super::{Action, Ended, Notice, RegionFields, ReviewAction, ReviewedFrame, ScreenPanel};
use crate::windows_app::accessibility::{Choice, Frame};
use crate::windows_app::view::page;
use crate::windows_app::view::sheet::{line, line_says, Paint, Sheet};
use crate::windows_app::view::Style;
use crate::windows_app::{LiveMeeting, SetupWindow};
use freely_desktop::icons::{icon_sized, Icon};
use freely_desktop::kit::{self, Mark, Role};
use freely_desktop::theme::{space, text, Tone};
use gpui::{
    div, prelude::*, px, rems, rgb, Context, Div, Focusable, KeyDownEvent, SharedString, Stateful,
};

/// A longer name would push the question off its line. The page names the
/// service and its model in full.
const SHORT_NAME: usize = 22;
/// A picture that is not there yet stands in this shape.
const AWAITED: [u32; 2] = [1600, 900];

impl Notice {
    fn label(self, style: Style) -> &'static str {
        match self {
            Self::Picker => style.t(
                "Windows couldn't show its list. Try again.",
                "Windows не смогла показать список. Попробуйте ещё раз.",
            ),
            Self::Preview => style.t(
                "The picture couldn't be taken. Try again.",
                "Не удалось сделать снимок. Попробуйте ещё раз.",
            ),
            Self::SourceLost => style.t(
                "That window or display is gone. Choose another one.",
                "Этого окна или дисплея больше нет. Выберите другое.",
            ),
            Self::Stale => style.t(
                "The picture is out of date and wasn't sent. Choose again.",
                "Кадр устарел и не отправлен. Выберите снова.",
            ),
            Self::Region => too_small(style),
            Self::Question => style.t(
                "Finish writing your question first.",
                "Сначала допишите вопрос.",
            ),
            Self::RetryChanged => style.t(
                "The answer has changed since. Go back and ask again.",
                "Ответ с тех пор изменился. Вернитесь и спросите снова.",
            ),
        }
    }
}

fn too_small(style: Style) -> &'static str {
    const { assert!(LEAST == 8) };
    style.t(
        "Choose at least 8 × 8 pixels inside the picture",
        "Выберите внутри кадра хотя бы 8 × 8 пикселей",
    )
}

fn send_question(provider: &str, style: Style) -> String {
    let short = !provider.is_empty() && provider.chars().count() <= SHORT_NAME;
    match (style.russian(), short) {
        (true, true) => format!("Отправить этот кадр в {provider}?"),
        (true, false) => "Отправить этот кадр?".into(),
        (false, true) => format!("Send this picture to {provider}?"),
        (false, false) => "Send this picture?".into(),
    }
}

/// The page that takes the place of the answer while the person asks about
/// the screen.
pub(in crate::windows_app) fn sheet(
    live: &LiveMeeting,
    style: Style,
    frame: Option<&Frame>,
    cx: &Context<SetupWindow>,
) -> Option<Sheet> {
    let state = &live.screen_control;
    if !super::active(live.status.phase) {
        return None;
    }
    let ScreenPanel::Review(action) = state.panel else {
        return None;
    };
    let recipient = live.meeting.screen.recipient()?;
    let page = Page {
        live,
        action,
        provider: &recipient.provider_label,
        recipient: [&recipient.provider_label, &recipient.model_id]
            .into_iter()
            .map(|name| name.as_str())
            .filter(|name| !name.is_empty())
            .collect::<Vec<_>>()
            .join(" · "),
        paint: Paint { style, frame, cx },
    };
    Some(match (&state.preview, &state.region) {
        (Some(preview), Some(region)) => page.part(preview, region),
        (Some(preview), None) if action == ReviewAction::Automatic => page.automatic(Some(preview)),
        (Some(preview), None) => page.check(Some(preview)),
        // The picture is on its way to Freely, or from it.
        (None, _) if state.pending_approval.is_some() && action == ReviewAction::Automatic => {
            page.automatic(None)
        }
        (None, _) if state.preparing || state.pending_approval.is_some() => page.check(None),
        (None, _) => page.choose(),
    })
}

struct Page<'a> {
    live: &'a LiveMeeting,
    action: ReviewAction,
    provider: &'a str,
    /// The service and the model that get the picture.
    recipient: String,
    paint: Paint<'a>,
}

impl Page<'_> {
    fn tr(&self, english: &'static str, russian: &'static str) -> &'static str {
        self.paint.style.t(english, russian)
    }

    fn notice(&self) -> Option<&'static str> {
        let notice = self.live.screen_control.notice?;
        Some(notice.label(self.paint.style))
    }

    fn sheet(
        &self,
        id: &'static str,
        title: impl Into<SharedString>,
        back: Action,
        body: Div,
    ) -> Sheet {
        Sheet {
            id,
            title: title.into(),
            place: self.live.screen_control.place.clone(),
            body,
            back: self.paint.back("screen-back", Choice::Screen(back)),
            reason: None,
            other: None,
            primary: None,
            enter: None,
        }
    }

    fn choose(&self) -> Sheet {
        let paint = self.paint;
        let state = &self.live.screen_control;
        let line = if state.picking {
            let words = self.tr(
                "Choose it in the list that Windows has opened.",
                "Выберите его в списке, который открыла Windows.",
            );
            paint.spoken(page::working_note("screen-pending", words), words)
        } else if let Some(words) = self.notice() {
            paint.spoken(page::status(Tone::Danger, words), words)
        } else {
            paint.sentence(self.tr(
                "Windows lists your windows and displays. You'll check the picture before it's sent.",
                "Windows покажет список окон и дисплеев. Перед отправкой вы увидите кадр.",
            ))
        };
        let same = matches!(self.action, ReviewAction::Retry(_)).then(|| {
            paint.sentence(self.tr(
                "Your question stays the same as before.",
                "Вопрос останется прежним.",
            ))
        });
        let label = self.tr("Choose a window or display", "Выбрать окно или дисплей");
        let choose = (!state.picking).then(|| {
            let choice = Choice::Screen(Action::Choose);
            let button = paint.primary("screen-source-choose", label, Some(choice), None);
            (label, button)
        });
        Sheet {
            enter: choose.is_some().then_some(Choice::Screen(Action::Choose)),
            primary: choose,
            ..self.sheet(
                "screen-choose",
                self.tr("What should your AI see?", "Что показать ИИ?"),
                Action::Close,
                page::stack().gap(px(space::S)).child(line).children(same),
            )
        }
    }

    /// Where the picture comes from.
    fn origin(&self, part: bool) -> Div {
        let source = self.live.screen_control.source_label.as_deref();
        let title = match source.map(str::trim).filter(|label| !label.is_empty()) {
            Some(source) if part => format!("{source}, {}", self.tr("a part", "часть")),
            Some(source) => source.to_owned(),
            None => self.tr("Your screen", "Ваш экран").to_owned(),
        };
        self.paint.name(title)
    }

    fn check(&self, preview: Option<&ReviewedFrame>) -> Sheet {
        let paint = self.paint;
        let state = &self.live.screen_control;
        let again = matches!(self.action, ReviewAction::Retry(_));
        let sending = state.pending_approval.is_some();
        let recipient = &self.recipient;
        let gets = match (paint.style.russian(), again) {
            (true, true) => format!("{recipient} получит его один раз вместе с прежним вопросом."),
            (true, false) => format!("{recipient} получит его один раз вместе с вопросом выше."),
            (false, true) => {
                format!("{recipient} gets it once, with the same question as before.")
            }
            (false, false) => format!("{recipient} gets it once, with the question above."),
        };
        let part = preview.is_some_and(|preview| preview.frame.selection.display_crop.is_some());
        let words = page::stack()
            .gap(px(space::S))
            .child(self.origin(part))
            .child(paint.sentence(gets));
        let mut more = Vec::new();
        if let Some(preview) = preview {
            let id = preview.frame.id;
            // A part of a part would be measured from the wrong corner.
            if !part {
                more.push(self.more(
                    "screen-region-edit",
                    self.tr("Show only a part", "Показать только часть"),
                    None,
                    Action::Edit(id),
                ));
            }
            if !again && self.live.meeting.supports_automatic_screen() {
                more.push(self.more(
                    "screen-auto-review",
                    self.tr("Automatic screen context", "Автоматический контекст экрана"),
                    Some(self.tr(
                        "A fresh picture when a question needs it",
                        "Новый кадр, когда он нужен для вопроса",
                    )),
                    Action::Automatic(id),
                ));
            }
        }
        let body = match preview {
            Some(preview) => {
                let picture = shown(&preview.image, paint.style);
                with_words(preview.size(), &state.place.scroll, picture, words, more)
            }
            None => with_words(
                AWAITED,
                &state.place.scroll,
                awaited(paint.style),
                words,
                more,
            ),
        };

        let written = self.live.question.as_ref().is_some_and(|question| {
            let input = question.input.read(paint.cx);
            !input.value().trim().is_empty()
        });
        let label = if sending {
            self.tr("Sending…", "Отправляем…")
        } else if again {
            self.tr("Send and try again", "Отправить и повторить")
        } else {
            self.tr("Send with my question", "Отправить с вопросом")
        };
        let taking = self.tr("Taking a picture…", "Делаем снимок…");
        let write = self.tr("Write a question first", "Сначала напишите вопрос");
        let wait = if sending {
            Some(None)
        } else if preview.is_none() {
            Some(Some(taking))
        } else if !again && !written {
            Some(Some(write))
        } else {
            None
        };
        let reason = match wait {
            Some(reason) => reason,
            // Words that are still being composed are written, but they are
            // not a question yet.
            None => self.notice(),
        };
        let approve =
            preview.map(|preview| Choice::Screen(Action::Approve(preview.frame.id, self.action)));
        let another = self.tr("Choose another", "Выбрать другое");
        Sheet {
            reason: reason.map(Into::into),
            other: (!sending).then(|| {
                let choice = Choice::Screen(Action::Choose);
                (
                    another,
                    paint.secondary("screen-source-choose", another, choice),
                )
            }),
            primary: Some((
                label,
                paint.primary("screen-send-once", label, approve, wait),
            )),
            ..self.sheet(
                "screen-check",
                send_question(self.provider, paint.style),
                Action::Close,
                page::stack().child(body),
            )
        }
    }

    /// A row that leads a step further.
    fn more(
        &self,
        id: &'static str,
        title: &'static str,
        detail: Option<&'static str>,
        action: Action,
    ) -> Stateful<Div> {
        let row = kit::choice_row(self.paint.style.theme, id, Mark::Disclosure, false, false)
            .child(page::row_text(title, detail.map(SharedString::from)));
        let name = detail.map_or_else(|| title.to_owned(), |detail| format!("{title} · {detail}"));
        page::opens(self.paint.control(row, name, Choice::Screen(action)))
    }

    fn part(&self, preview: &ReviewedFrame, region: &RegionFields) -> Sheet {
        let paint = self.paint;
        let part = region.part(paint.cx);
        let id = preview.frame.id;
        let size = match (part, paint.style.russian()) {
            (Some([_, _, width, height]), true) => format!("{width} × {height} пикс."),
            (Some([_, _, width, height]), false) => format!("{width} × {height} pixels"),
            (None, _) => self.tr("No part yet", "Часть не выбрана").to_owned(),
        };
        let labels = [
            self.tr("Left", "Слева"),
            self.tr("Top", "Сверху"),
            self.tr("Width", "Ширина"),
            self.tr("Height", "Высота"),
        ];
        let mut fields = labels
            .into_iter()
            .zip(&region.fields)
            .map(|(label, field)| {
                page::stack()
                    .flex_1()
                    .min_w_0()
                    .gap(px(space::XXS))
                    .child(
                        paint.spoken(
                            div()
                                .text_size(text::caption())
                                .line_height(rems(1.125))
                                .text_color(rgb(paint.style.theme.palette.muted))
                                .child(label),
                            label,
                        ),
                    )
                    .child(
                        page::stack()
                            .text_size(text::body())
                            .line_height(rems(1.25))
                            .child(field.clone()),
                    )
            });
        // They stand under the picture in one line, or in two where large text
        // needs it. The page never ends in the middle of them.
        let row = || div().flex().gap(px(space::M));
        let pairs = [(); 2].map(|()| {
            let pair = row().flex_1().min_w(rems(9.5));
            pair.children(fields.by_ref().take(2))
        });
        let fields = page::whole(row().flex_wrap().children(pairs));
        let words = page::stack()
            .gap(px(space::S))
            .child(paint.name(size.clone()))
            .child(paint.sentence(self.tr(
                "Drag over the picture. Arrow keys move the part, and with Ctrl they resize it. Shift takes bigger steps.",
                "Выделите часть мышью. Стрелки двигают её, а с Ctrl меняют размер. С Shift шаг больше.",
            )));
        let editor = editor(
            &preview.image,
            part,
            region.extent,
            &self.live.view.region_drag.preview,
            format!("{} · {size}", self.tr("Picture", "Кадр")),
            paint,
        );
        let body = with_words(
            preview.size(),
            &self.live.screen_control.place.scroll,
            editor,
            words,
            Vec::new(),
        );
        let label = self.tr("Use this part", "Взять эту часть");
        let wait = region
            .crop(paint.cx)
            .is_none()
            .then(|| Some(too_small(paint.style)));
        let choice = Choice::Screen(Action::Region(id));
        let enter = wait.is_none().then(|| choice.clone());
        let page = page::stack().gap(px(space::L)).child(body).child(fields);
        // The fields have one line, so Enter in them goes on as well.
        let typed = region
            .fields
            .each_ref()
            .map(|field| field.focus_handle(paint.cx));
        let page = page.on_key_down(paint.cx.listener({
            let enter = enter.clone();
            move |view, event: &KeyDownEvent, window, cx| {
                let key = &event.keystroke;
                let pressed = key.key == "enter" && !event.is_held && !key.modifiers.modified();
                let Some(choice) = enter.clone().filter(|_| {
                    pressed
                        && typed.iter().any(|field| field.is_focused(window))
                        && view.actions.is_none()
                        && view.settings_accepts_control(window)
                }) else {
                    return;
                };
                cx.stop_propagation();
                choice.invoke(view, window, cx);
            }
        }));
        Sheet {
            reason: wait.flatten().map(Into::into),
            primary: Some((
                label,
                paint.primary("screen-region-preview", label, Some(choice), wait),
            )),
            enter,
            ..self.sheet(
                "screen-part",
                self.tr("Which part should it see?", "Какую часть показать?"),
                Action::Back(id),
                page,
            )
        }
    }

    fn automatic(&self, preview: Option<&ReviewedFrame>) -> Sheet {
        let paint = self.paint;
        let recipient = &self.recipient;
        let gets = if paint.style.russian() {
            format!(
                "Когда вопрос касается экрана, Freely делает новый кадр и отправляет его в {recipient}. Это относится и к автоматическим ответам, если они включены."
            )
        } else {
            format!(
                "When a question is about the screen, Freely takes a fresh picture and sends it to {recipient}. Automatic answers do this too, if they are on."
            )
        };
        let part = preview.is_some_and(|preview| preview.frame.selection.display_crop.is_some());
        let words = page::stack()
            .gap(px(space::M))
            .child(self.origin(part))
            .child(paint.sentence(gets))
            .child(paint.sentence(self.tr(
                "You can turn it off at any time. Hiding Freely turns it off too.",
                "Отключить можно в любой момент. Если скрыть Freely, контекст тоже отключится.",
            )));
        let scroll = &self.live.screen_control.place.scroll;
        let body = match preview {
            Some(preview) => {
                let picture = shown(&preview.image, paint.style);
                with_words(preview.size(), scroll, picture, words, Vec::new())
            }
            None => with_words(AWAITED, scroll, awaited(paint.style), words, Vec::new()),
        };
        let (label, choice, back) = match preview {
            Some(preview) => (
                self.tr("Turn on for this meeting", "Включить на эту встречу"),
                Some(Choice::Screen(Action::Approve(
                    preview.frame.id,
                    self.action,
                ))),
                Action::Back(preview.frame.id),
            ),
            // An approval on its way can only be taken back.
            None => (self.tr("Turning on…", "Включаем…"), None, Action::Close),
        };
        Sheet {
            reason: self.notice().map(Into::into),
            primary: Some((
                label,
                paint.primary("screen-auto-enable", label, choice, None),
            )),
            ..self.sheet(
                "screen-automatic",
                self.tr(
                    "Turn on automatic screen context?",
                    "Включить автоматический контекст экрана?",
                ),
                back,
                page::stack().child(body),
            )
        }
    }
}

/// What the meeting says about the screen outside those pages: that
/// automatic screen context is on, that it ended by itself, or that the list
/// of Windows is still open.
pub(in crate::windows_app) fn render(
    live: &LiveMeeting,
    style: Style,
    accessibility: Option<&Frame>,
    cx: &Context<SetupWindow>,
) -> Div {
    let paint = Paint {
        style,
        frame: accessibility,
        cx,
    };
    let state = &live.screen_control;
    let p = style.theme.palette;
    let glyph = |icon, ink| icon_sized(icon, rems(1.)).text_color(rgb(ink));
    if state.automatic() {
        let on = style.t("Screen context is on", "Контекст экрана включён");
        let words = match &state.source_label {
            Some(source) => format!("{on}: {source}"),
            None => on.to_owned(),
        };
        let gets = style.t(
            "Your AI gets a fresh picture when a question needs it.",
            "ИИ получает новый кадр, когда он нужен для вопроса.",
        );
        let off = paint.small(
            kit::button("screen-auto-turn-off", style.t("Turn off", "Отключить")),
            style.t("Turn off screen context", "Отключить контекст экрана"),
            Choice::Screen(Action::Close),
        );
        let says = format!("{words}. {gets}");
        return line(
            glyph(Icon::Screen, p.success),
            paint.spoken(line_says(style, &words, gets), says),
            [off],
        );
    }
    if let Some(ended) = state.ended {
        let title = style.t(
            "Automatic screen context turned off",
            "Автоматический контекст экрана отключён",
        );
        let why = match ended {
            Ended::Hidden => style.t(
                "It ends when Freely is hidden.",
                "Он отключается, когда Freely скрыт.",
            ),
            Ended::Paused => style.t(
                "It ends when the meeting is paused.",
                "Он отключается, когда встреча на паузе.",
            ),
            Ended::SourceLost => style.t(
                "That window or display is gone.",
                "Этого окна или дисплея больше нет.",
            ),
        };
        let again = style.t("Choose again", "Выбрать снова");
        let again = paint.small(
            kit::button("screen-choose-again", again),
            again,
            Choice::Screen(Action::Open),
        );
        let close = style.t("Dismiss", "Закрыть");
        let dismiss = paint
            .small(
                kit::icon_button("screen-dismiss-notice", Icon::Close).role(Role::Quiet),
                close,
                Choice::Screen(Action::Dismiss),
            )
            .tooltip(kit::tooltip(style.theme, close));
        return line(
            glyph(Icon::Info, p.muted),
            paint.spoken(line_says(style, title, why), format!("{title}. {why}")),
            [again, dismiss],
        );
    }
    if state.picking && state.review().is_none() {
        let words = style.t(
            "Close the list that Windows has opened to ask your AI again.",
            "Чтобы снова спрашивать ИИ, закройте список, который открыла Windows.",
        );
        return line(
            glyph(Icon::Info, p.muted),
            paint.spoken(page::stack().child(page::sentence(words)), words),
            [],
        );
    }
    div()
}
