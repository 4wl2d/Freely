//! Presentation as a page of the meeting: which window others see, and what
//! to share in the call once it runs.
use super::{can_pick_source, error_label, state_value, Action, Pending, Picker};
use crate::appearance::theme;
use crate::native::meeting_accessibility::{ControlState, Frame as AccessibilityFrame, Target};
use crate::preparation::page::{self, Fit, Water};
use crate::view::meeting::sheet::{waiting, Sheet};
use crate::view::{text, PanelView};
use freely_desktop::icons::{icon_sized, Icon};
use freely_desktop::kit::{self, Mark, Role, Size};
use freely_desktop::theme::{space, text as type_scale, Tone};
use freely_mac_host::protocol::{
    MeetingLanguage, PresentationFailure, PresentationPhase, PresentationSource, PresentationStatus,
};
use gpui::{div, prelude::*, px, rems, rgb, Context, Div, Stateful};

pub(in crate::view) fn render(
    view: &PanelView,
    language: MeetingLanguage,
    frame: Option<&AccessibilityFrame>,
    cx: &Context<PanelView>,
) -> Option<Sheet> {
    let status = view.presentation_status()?;
    let presentation = &view.presentation_picker;
    let picker = presentation
        .controller(status)
        .filter(|_| presentation.open)?;
    let page = Page {
        view,
        picker,
        status,
        language,
        frame,
        cx,
    };
    let blocked = picker.pending() == Some(Pending::Permission)
        || (picker.pending.is_none()
            && picker.error == Some(PresentationFailure::PermissionRequired));
    Some(if blocked {
        page.blocked()
    } else if can_pick_source(status) {
        page.choose()
    } else {
        page.running()
    })
}

struct Page<'a> {
    view: &'a PanelView,
    picker: &'a Picker,
    status: &'a PresentationStatus,
    language: MeetingLanguage,
    frame: Option<&'a AccessibilityFrame>,
    cx: &'a Context<'a, PanelView>,
}

impl Page<'_> {
    fn tr(&self, english: &'static str, russian: &'static str) -> &'static str {
        text(self.language, english, russian)
    }

    fn sheet(&self, title: &'static str, body: Div, water: Water) -> Sheet {
        let marker = self.frame.map(|frame| {
            let state = state_value(Some(self.picker), self.status, self.language);
            frame
                .marker(Target::PresentationState, title.into(), Some(state))
                .into_any_element()
        });
        Sheet {
            title: title.into(),
            marker,
            blocked: false,
            scroll: self.view.scroll.clone(),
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

    fn water(&self) -> Water {
        let (id, label) = ("freely-presentation-close", self.tr("Back", "Назад"));
        Water::default().lead(Some(self.bind(
            page::way_back(id, label, false),
            id,
            label,
            Action::Close,
        )))
    }

    fn large(id: &'static str, label: &'static str, role: Role, disabled: bool) -> Stateful<Div> {
        kit::button(id, label)
            .role(role)
            .size(Size::Large)
            .disabled(disabled)
            .build(theme())
            .py(px(space::XS))
    }

    fn other(&self, id: &'static str, label: &'static str, action: Action) -> page::Adaptive {
        let button = kit::button(id, label).build(theme());
        page::snug(self.bind(button, id, label, action), label, Fit::Secondary)
    }

    fn spoken(&self, element: Div, target: Target, label: &'static str, value: &str) -> Div {
        element.relative().when_some(self.frame, |element, frame| {
            element.child(frame.marker(target, label.into(), Some(value.to_owned())))
        })
    }

    fn notice(&self, line: Div, words: &str) -> Div {
        self.spoken(
            line,
            Target::PresentationNotice,
            "Freely Presentation",
            words,
        )
    }

    /// What to share in the call, and that Protection may leave it empty.
    fn sharing(&self) -> Div {
        let share = self.tr(
            "In your call, share only Freely Presentation. This panel isn't in it.",
            "Во встрече показывайте только Freely Presentation. Панели там нет.",
        );
        let hidden = self.tr(
            "Privacy is on and covers that window too. Others may see it empty, so check with them first.",
            "Защита включена и действует и на это окно. Участники могут видеть его пустым, проверьте это заранее.",
        );
        let says = if self.view.capture_privacy {
            format!("{share} {hidden}")
        } else {
            share.to_owned()
        };
        self.spoken(
            page::stack()
                .gap(px(space::XS))
                .child(page::sentence(share))
                .when(self.view.capture_privacy, |words| {
                    words.child(page::status(Tone::Warning, hidden))
                }),
            Target::PresentationInstructions,
            self.tr("Sharing instructions", "Как показать окно"),
            &says,
        )
    }

    fn blocked(&self) -> Sheet {
        let asking = self.picker.pending.is_some();
        let help = self.tr(
            "Turn on Freely in Privacy & Security, under Screen & System Audio Recording. Then come back.",
            "Включите Freely в разделе «Конфиденциальность и безопасность» › «Запись экрана и системного аудио» и вернитесь сюда.",
        );
        let waits = self.tr("Waiting for screen access…", "Ждём доступ к экрану…");
        let words = if asking { waits } else { help };
        let line = page::stack()
            .gap(px(space::M))
            .child(page::sentence(help))
            .when(asking, |line| {
                line.child(page::working_note("presentation-pending", waits))
            });
        let settings = self.tr("Open System Settings", "Открыть Системные настройки");
        let id = "freely-presentation-open-privacy";
        let open = self.bind(
            Self::large(id, settings, Role::Primary, false),
            id,
            settings,
            Action::OpenPrivacySettings,
        );
        let water = self
            .water()
            .other((!asking).then(|| {
                self.other(
                    "freely-presentation-permission",
                    self.tr("Check again", "Проверить снова"),
                    Action::RequestPermission,
                )
            }))
            .primary(Some(page::snug(open, settings, Fit::Primary)));
        Sheet {
            blocked: true,
            ..self.sheet(
                self.tr("Freely can't see your screen", "Freely не видит ваш экран"),
                self.notice(line, words),
                water,
            )
        }
    }

    fn choose(&self) -> Sheet {
        let picker = self.picker;
        let pending = picker.pending();
        let ready = pending.is_none();
        let empty = picker.sources.is_empty();
        let looking = pending == Some(Pending::Sources);
        let starting = pending == Some(Pending::Start);
        let line = if looking || (pending.is_some() && !starting) {
            let words = super::pending_label(pending.unwrap_or(Pending::Sources), self.language);
            Some((page::working_note("presentation-pending", words), words))
        } else if let Some(error) = picker.error {
            let words = error_label(error, self.language);
            Some((page::status(Tone::Danger, words), words))
        } else if empty {
            let words = self.tr(
                "No other window is open. Open the one you want to present, then refresh the list.",
                "Других окон нет. Откройте то, которое хотите показать, и обновите список.",
            );
            Some((page::sentence(words), words))
        } else if self.status.phase == PresentationPhase::Neutral {
            let words = self.tr(
                "The last window is gone, so others see an empty page.",
                "Прежнее окно закрылось, участники видят пустую страницу.",
            );
            Some((page::status(Tone::Warning, words), words))
        } else {
            None
        };
        let selected = picker
            .selected
            .as_ref()
            .filter(|id| picker.sources.iter().any(|source| &source.id == *id));
        let rows = page::choices().children(
            picker
                .sources
                .iter()
                .enumerate()
                .map(|(index, source)| self.source(index, source, selected, ready)),
        );
        let sharing = self.sharing();
        let line = line.map(|(line, words)| self.notice(line, words));
        // Where only a few lines show, the windows come first. The page says
        // again what to share once the output runs.
        let body = page::stack().child(page::adaptive(move |room, _| {
            let list = page::stack().gap(px(space::M));
            if room.height < 300. {
                list.children(line).child(rows).child(sharing)
            } else {
                list.child(sharing).children(line).child(rows)
            }
        }));

        let id = "freely-presentation-start";
        let start = if starting {
            self.tr("Starting…", "Запускаем…")
        } else {
            self.tr("Start Presentation", "Начать презентацию")
        };
        let choose = self.tr("Choose a window first", "Сначала выберите окно");
        let button = Self::large(id, start, Role::Primary, !ready || selected.is_none());
        let button = match selected.filter(|_| ready) {
            Some(source) => self.bind(button, id, start, Action::Start(source.clone())),
            // No window is ever named by an empty id, so this one can never
            // start anything.
            None => waiting(
                button,
                id,
                start,
                (!starting).then_some(choose),
                Action::Start(String::new()),
                self.frame,
            ),
        };
        let refresh = self.tr("Refresh the list", "Обновить список");
        let refresh_id = "freely-presentation-refresh";
        let water = self.water();
        let water = if empty && ready {
            let button = self.bind(
                Self::large(refresh_id, refresh, Role::Primary, false),
                refresh_id,
                refresh,
                Action::Refresh,
            );
            water.primary(Some(page::snug(button, refresh, Fit::Primary)))
        } else {
            water
                .other(ready.then(|| self.other(refresh_id, refresh, Action::Refresh)))
                .primary((!empty).then(|| page::snug(button, start, Fit::Primary)))
        };
        self.sheet(
            self.tr(
                "Which window should others see?",
                "Какое окно показать участникам?",
            ),
            body,
            water,
        )
    }

    fn source(
        &self,
        index: usize,
        source: &PresentationSource,
        selected: Option<&String>,
        ready: bool,
    ) -> Stateful<Div> {
        let theme = theme();
        let chosen = selected == Some(&source.id);
        let action = Action::Select(source.id.clone());
        let choice = crate::native::meeting_accessibility::Choice::from(action);
        let send = self.view.send.clone();
        kit::choice_row(
            theme,
            ("presentation-source", index),
            Mark::Radio,
            chosen,
            !ready,
        )
        .relative()
        .child(
            page::text_lines::cut(1, {
                let label = source.label.clone();
                move || label.clone()
            })
            .flex_1()
            .text_size(type_scale::body())
            .text_color(rgb(theme.palette.ink)),
        )
        .child(page::row_bounds())
        .when_some(self.frame, |row, frame| {
            row.child(frame.choice_marker_with_state(
                format!("freely-presentation-source-{index}"),
                source.label.clone(),
                choice.clone(),
                ControlState::radio(chosen).enabled(ready),
            ))
        })
        .when(ready, |row| {
            row.on_click(move |_, _, _| {
                let _ = send.send(choice.clone().message());
            })
        })
    }

    /// The output runs. The answer has its own controls for it.
    fn running(&self) -> Sheet {
        let starting = self.status.phase == PresentationPhase::Starting;
        let window = self
            .status
            .source
            .as_ref()
            .map(|source| source.label.clone())
            .unwrap_or_default();
        let answer = if self.status.shows_answer {
            self.tr("It also shows your answer.", "В ней же показан ваш ответ.")
        } else {
            self.tr(
                "To add an answer, press Show this answer under it.",
                "Чтобы добавить ответ, нажмите под ним «Показать этот ответ».",
            )
        };
        let line = if let Some(pending) = self.picker.pending() {
            let words = super::pending_label(pending, self.language);
            Some((page::working_note("presentation-pending", words), words))
        } else if let Some(error) = self.picker.error {
            let words = error_label(error, self.language);
            Some((page::status(Tone::Danger, words), words))
        } else {
            None
        };
        let body = page::stack()
            .gap(px(space::M))
            .child(self.sharing())
            .child(
                page::beside(
                    icon_sized(Icon::Present, rems(1.)).text_color(rgb(theme().palette.success)),
                    div()
                        .line_height(rems(1.25))
                        .child(page::text_lines::cut(2, move || {
                            page::row_title(window.clone())
                        }))
                        .when(!starting, |words| words.child(page::sentence(answer))),
                )
                .pt(px(space::M)),
            )
            .children(line.map(|(line, words)| self.notice(line, words)));
        let label = self.tr("Stop Presentation", "Остановить презентацию");
        let id = "freely-presentation-stop";
        let can_stop = self.picker.can_stop(self.status);
        let stop = can_stop.then(|| {
            let button = Self::large(id, label, Role::Secondary, false);
            page::snug(
                self.bind(button, id, label, Action::Stop),
                label,
                Fit::Primary,
            )
        });
        let title = if starting {
            self.tr("Starting Presentation…", "Запускаем презентацию…")
        } else {
            self.tr("Presentation is on", "Презентация идёт")
        };
        self.sheet(title, body, self.water().primary(stop))
    }
}
