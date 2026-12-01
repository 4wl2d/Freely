use super::local_answers::{self, LocalAnswers};
use super::preparation::{self, text, Preparation};
use super::{Message, EDITOR_HEIGHT};
use freely_mac_host::protocol::{
    MeetingLanguage, MeetingQuickAction, PanelSnapshot, Route, SessionSnapshot, ShellAction,
};
use freely_storage::LocalAnswerSettings;
use gpui::{
    div, point, prelude::*, px, rgb, rgba, App, ClickEvent, Context, Div, Render, ScrollHandle,
    Stateful, Window,
};
use tokio::sync::mpsc::UnboundedSender;

pub struct PanelView {
    pub route: Route,
    pub session: SessionSnapshot,
    pub session_running: bool,
    pub probe_tick: Option<usize>,
    pub preparation: Option<Preparation>,
    pub(super) local_answers: Option<LocalAnswers>,
    scroll: ScrollHandle,
    pub(super) send: UnboundedSender<Message>,
}

impl PanelView {
    pub fn new(
        snapshot: &PanelSnapshot,
        session: SessionSnapshot,
        session_running: bool,
        preparation: Option<Preparation>,
        local_answer: Option<LocalAnswerSettings>,
        send: UnboundedSender<Message>,
    ) -> Self {
        let scroll = ScrollHandle::new();
        scroll.set_offset(point(px(0.0), px(snapshot.scroll.min(0.0))));
        Self {
            route: snapshot.route,
            session,
            session_running,
            probe_tick: None,
            local_answers: preparation
                .as_ref()
                .map(|_| LocalAnswers::new(local_answer)),
            preparation,
            scroll,
            send,
        }
    }

    pub fn scroll_offset(&self) -> f32 {
        self.scroll.offset().y.into()
    }

    pub fn select_route(&mut self, route: Route) {
        if std::mem::discriminant(&self.route) != std::mem::discriminant(&route) {
            self.route = route;
            self.scroll.set_offset(point(px(0.0), px(0.0)));
        }
    }

    fn action(&self, id: &'static str, label: &'static str, action: ShellAction) -> Stateful<Div> {
        let send = self.send.clone();
        button(id, label, false).on_click(move |_: &ClickEvent, _: &mut Window, _: &mut App| {
            let _ = send.send(Message::Action(action.clone()));
        })
    }

    pub fn update_session(&mut self, running: bool, snapshot: SessionSnapshot) {
        if let Some(prep) = &mut self.preparation {
            if running && !self.session_running {
                prep.session_started();
            } else if !running && self.session_running {
                prep.session_ended();
            }
            if !running {
                prep.submitting = false;
            }
        }
        if !running && self.session_running && self.preparation.is_some() {
            self.select_route(Route::Answer);
        }
        self.session = snapshot;
        self.session_running = running;
    }
}

fn button(id: &'static str, label: &'static str, selected: bool) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(28.0))
        .flex()
        .items_center()
        .px_3()
        .rounded(px(6.0))
        .cursor_pointer()
        .bg(if selected {
            rgba(0x799fff42)
        } else {
            rgba(0xffffff12)
        })
        .hover(|style| style.bg(rgba(0xffffff28)))
        .child(label)
}

impl Render for PanelView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let language = self
            .preparation
            .as_ref()
            .map_or(MeetingLanguage::English, |prep| {
                prep.choices.interface_language
            });
        let tr = |english, russian| text(language, english, russian);
        let answer_settings = self.local_answers.as_ref().filter(|local| local.open);
        let status = if answer_settings.is_some() {
            tr("Local answer models", "Локальные модели ответов").into()
        } else if let Some(update) = self.probe_tick {
            format!("Passive update {update}/100")
        } else if self.session.status.is_empty() {
            tr("Idle", "Ожидание").to_string()
        } else {
            session_status(&self.session.status, language)
        };
        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_3()
            .h(px(26.0))
            .child(div().text_lg().child("Freely"))
            .child(div().flex_1().text_color(rgb(0xb9c5dc)).child(status))
            .when(self.session_running, |header| {
                let elapsed = self.session.elapsed_seconds;
                let timer = format!("{:02}:{:02}", elapsed / 60, elapsed % 60);
                header.child(timer)
            })
            .when(
                self.preparation.is_some() && !self.session_running && answer_settings.is_none(),
                |header| {
                    header.child(self.action(
                        "enable-shortcuts",
                        tr("Enable shortcuts", "Включить клавиши"),
                        ShellAction::EnableShortcuts,
                    ))
                },
            )
            .child(self.action("hide", tr("Hide", "Скрыть"), ShellAction::Hide));

        let panel = div()
            .flex()
            .flex_col()
            .size_full()
            .bg(rgba(0x1c1d20d9))
            .rounded(px(12.0))
            .p_4()
            .gap_3()
            .text_color(rgb(0xf2f4f8))
            .child(header);
        if let Some(prep) = self.preparation.as_ref().filter(|_| !self.session_running) {
            if let Some(local) = answer_settings {
                return panel.child(local_answers::render(local, language, cx));
            }
            return panel.child(preparation::render(prep, self, cx));
        }

        let controls = div()
            .flex()
            .flex_none()
            .gap_2()
            .child(if self.session_running {
                self.action(
                    "end",
                    tr("End meeting", "Завершить встречу"),
                    ShellAction::End,
                )
            } else {
                self.action("start", "Start", ShellAction::Start)
            })
            .child(self.action(
                "focus-question",
                tr("Focus question", "Поле вопроса"),
                ShellAction::FocusQuestion,
            ))
            .when(self.session_running, |controls| {
                let send = self.send.clone();
                controls
                    .child(self.action(
                        "pause",
                        if self.session.status == "Paused" {
                            tr("Resume", "Продолжить")
                        } else {
                            tr("Pause", "Пауза")
                        },
                        ShellAction::TogglePause,
                    ))
                    .child(
                        button("ask", tr("Ask", "Спросить"), false).on_click(move |_, _, _| {
                            let _ = send.send(Message::SubmitDraft);
                        }),
                    )
            });

        let tabs = div()
            .flex()
            .flex_none()
            .gap_2()
            .child(
                button(
                    "answer-tab",
                    tr("Answer", "Ответ"),
                    matches!(self.route, Route::Answer),
                )
                .on_click(cx.listener(|view, _, _, cx| {
                    view.select_route(Route::Answer);
                    cx.notify();
                })),
            )
            .child(
                button(
                    "transcript-tab",
                    tr("Transcript", "Транскрипт"),
                    matches!(self.route, Route::Transcript),
                )
                .on_click(cx.listener(|view, _, _, cx| {
                    view.select_route(Route::Transcript);
                    cx.notify();
                })),
            );

        let quick_actions = [
            (
                "quick-hint",
                tr("Hint", "Подсказать"),
                MeetingQuickAction::Hint,
            ),
            (
                "quick-say",
                tr("What to say", "Что сказать"),
                MeetingQuickAction::Say,
            ),
            (
                "quick-clarify",
                tr("Clarify", "Уточнить"),
                MeetingQuickAction::Clarify,
            ),
            (
                "quick-summary",
                tr("Summary · 5 min", "Итоги · 5 мин"),
                MeetingQuickAction::Summary,
            ),
        ];
        let body = div()
            .id("session-content")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap_2()
            .p_2()
            .overflow_y_scroll()
            .track_scroll(&self.scroll);
        let body = match self.route {
            Route::Answer => body
                .when(
                    !self.session.generation_status.is_empty()
                        && self.session.generation_status != "Idle",
                    |body| {
                        body.child(
                            div()
                                .flex_none()
                                .text_color(rgb(0xb9c5dc))
                                .child(self.session.generation_status.clone()),
                        )
                    },
                )
                .child(if self.session.answer.is_empty() {
                    tr("Answers appear here.", "Здесь появятся ответы.").to_string()
                } else {
                    self.session.answer.clone()
                }),
            Route::Transcript => {
                if self.session.transcript.is_empty() {
                    body.child(tr(
                        "Transcript appears as people speak.",
                        "Здесь появятся реплики участников.",
                    ))
                } else {
                    body.children(self.session.transcript.iter().map(|line| {
                        div()
                            .flex_none()
                            .child(div().text_color(rgb(0xb9c5dc)).child(line.source.clone()))
                            .child(line.text.clone())
                    }))
                }
            }
        };

        panel
            .child(
                div()
                    .flex_none()
                    .h(px(EDITOR_HEIGHT as f32))
                    .rounded(px(8.0))
                    .bg(rgba(0xffffff0d)),
            )
            .child(controls)
            .when(
                self.session_running && self.preparation.is_some(),
                |panel| {
                    panel.child(div().flex().flex_wrap().flex_none().gap_2().children(
                        quick_actions.into_iter().map(|(id, label, action)| {
                            self.action(id, label, ShellAction::QuickAction { action })
                        }),
                    ))
                },
            )
            .child(tabs)
            .when_some(self.session.error.as_deref(), |panel, error| {
                panel.child(
                    div()
                        .flex_none()
                        .text_color(rgb(0xffbead))
                        .child(error.to_string()),
                )
            })
            .child(body)
    }
}

fn session_status(status: &str, language: MeetingLanguage) -> String {
    let tr = |english, russian| text(language, english, russian);
    match status {
        "Idle" | "Stopped" => tr("Idle", "Ожидание"),
        "Preparing" => tr("Preparing…", "Подготовка…"),
        "Running" => tr("Listening", "Слушаю"),
        "Paused" => tr("Paused", "Пауза"),
        "Recovering" => tr("Recovering…", "Восстановление…"),
        "Stopping" => tr("Ending…", "Завершение…"),
        "Failed" => tr("Unable to start", "Не удалось запустить"),
        _ => status,
    }
    .to_string()
}
