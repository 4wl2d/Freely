use super::{model_bytes, Desktop, LiveMeeting, ModelState, SetupWindow, SourceChooser};
use freely_core::{AudioSource, SessionPhase, SourceStatus, TranscriptFinality};
use freely_storage::{InterfaceLanguage, SystemAudioScope};
use gpui::{
    div, prelude::*, rgb, Context, Div, ElementId, FontWeight, KeyDownEvent, SharedString,
    Stateful, Window, WindowAppearance,
};

#[derive(Clone, Copy)]
struct Style {
    language: InterfaceLanguage,
    canvas: u32,
    surface: u32,
    ink: u32,
    muted: u32,
    outline: u32,
    accent: u32,
}

impl Style {
    fn new(window: &Window, language: InterfaceLanguage) -> Self {
        let (canvas, surface, ink, muted, outline, accent) = match window.appearance() {
            WindowAppearance::Dark | WindowAppearance::VibrantDark => {
                (0x181a1e, 0x22252b, 0xf0f3f8, 0xb6bfcc, 0x383e48, 0x91bdff)
            }
            _ => (0xf4f6fa, 0xffffff, 0x171e2b, 0x4b576b, 0xd5dde9, 0x1a55a9),
        };
        Self {
            language,
            canvas,
            surface,
            ink,
            muted,
            outline,
            accent,
        }
    }

    fn t(self, english: &'static str, russian: &'static str) -> &'static str {
        match self.language {
            InterfaceLanguage::English => english,
            InterfaceLanguage::Russian => russian,
        }
    }

    fn muted(self, text: impl Into<SharedString>) -> Div {
        div()
            .text_sm()
            .text_color(rgb(self.muted))
            .child(text.into())
    }

    fn box_(self) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_2()
            .rounded_lg()
            .border_1()
            .border_color(rgb(self.outline))
            .bg(rgb(self.surface))
            .p_4()
    }

    fn control(
        self,
        cx: &Context<SetupWindow>,
        id: impl Into<ElementId>,
        text: impl Into<SharedString>,
        emphasis: bool,
        apply: impl Fn(&mut SetupWindow, &mut Context<SetupWindow>) + Clone + 'static,
    ) -> Stateful<Div> {
        let key = apply.clone();
        div()
            .id(id)
            .tab_index(0)
            .cursor_pointer()
            .rounded_md()
            .px_2()
            .py_1()
            .border_1()
            .border_color(rgb(if emphasis { self.accent } else { self.outline }))
            .text_color(rgb(if emphasis { self.accent } else { self.ink }))
            .hover(move |style| style.bg(rgb(self.canvas)))
            .focus(move |style| style.border_color(rgb(self.accent)).bg(rgb(self.canvas)))
            .child(text.into())
            .on_click(cx.listener(move |this, _, _, cx| apply(this, cx)))
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                    cx.stop_propagation();
                    key(this, cx);
                }
            }))
    }

    fn source_name(self, source: AudioSource) -> &'static str {
        match source {
            AudioSource::LocalUser => self.t("Microphone", "Микрофон"),
            AudioSource::SystemAudio => self.t("Computer audio", "Звук компьютера"),
        }
    }

    fn source_status(self, status: Option<&SourceStatus>) -> &'static str {
        match status {
            Some(SourceStatus::Preparing) => self.t("Starting…", "Подключается…"),
            Some(SourceStatus::Running) => self.t("Listening", "Слушаю"),
            Some(SourceStatus::Paused) => self.t("Paused", "Пауза"),
            Some(SourceStatus::Failed(_)) => self.t("Unavailable", "Недоступен"),
            _ => self.t("Off", "Выкл."),
        }
    }
}

impl Render for SetupWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let language = self
            .desktop
            .as_ref()
            .map_or(InterfaceLanguage::English, |d| {
                d.settings.interface_language
            });
        let style = Style::new(window, language);

        let screen = match self.desktop.as_ref() {
            Some(desktop) => render_desktop(desktop, style, cx),
            None => div()
                .child(
                    div()
                        .text_xl()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Prepare a meeting"),
                )
                .child(style.muted("Speech is local by default. Capture is off.")),
        };

        div()
            .relative()
            .size_full()
            .bg(rgb(style.canvas))
            .text_color(rgb(style.ink))
            .child(
                div()
                    .id("meeting-panel")
                    .tab_group()
                    .size_full()
                    .overflow_y_scroll()
                    .p_6()
                    .child(screen)
                    .on_key_down(|event: &KeyDownEvent, window, cx| {
                        if event.keystroke.key == "tab" {
                            cx.stop_propagation();
                            if event.keystroke.modifiers.shift {
                                window.focus_prev();
                            } else {
                                window.focus_next();
                            }
                        }
                    }),
            )
            .when_some(self.smoke_color, |root, color| {
                root.child(
                    div()
                        .absolute()
                        .bottom_0()
                        .left_0()
                        .right_0()
                        .h_10()
                        .bg(rgb(color)),
                )
            })
    }
}

fn render_desktop(desktop: &Desktop, style: Style, cx: &Context<SetupWindow>) -> Div {
    let content = match desktop.meeting.as_ref() {
        Some(live) => render_meeting(live, style, cx),
        None if desktop.stopping => div().child(style.t("Ending meeting…", "Завершаем встречу…")),
        None => render_setup(desktop, style, cx),
    };
    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(content)
        .when_some(desktop.error.as_ref(), |element, error| {
            element.child(style.muted(error.clone()))
        })
}

fn render_setup(desktop: &Desktop, style: Style, cx: &Context<SetupWindow>) -> Div {
    let alternate = match style.language {
        InterfaceLanguage::English => ("Русский", InterfaceLanguage::Russian),
        InterfaceLanguage::Russian => ("English", InterfaceLanguage::English),
    };
    div()
        .flex()
        .flex_col()
        .gap_4()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_xl()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(style.t("Prepare a meeting", "Подготовка к встрече")),
                )
                .child(
                    style.control(cx, "language", alternate.0, false, move |view, cx| {
                        view.edit_settings(cx, |settings| {
                            settings.interface_language = alternate.1
                        });
                    }),
                ),
        )
        .child(style.muted(style.t(
            "Freely transcribes on your PC. Capture is off until you start the meeting.",
            "Freely расшифровывает речь на вашем компьютере. Захват выключен до начала встречи.",
        )))
        .child(render_model(desktop, style, cx))
        .child(render_sources(desktop, style, cx))
        .when(desktop.can_start(), |container| {
            container.child(style.control(
                cx,
                "start",
                style.t("Start meeting", "Начать встречу"),
                true,
                SetupWindow::start_meeting,
            ))
        })
}

fn render_model(desktop: &Desktop, style: Style, cx: &Context<SetupWindow>) -> Div {
    const MIB: f64 = 1024.0 * 1024.0;
    let (current, total) = model_bytes(&desktop.installation);
    let size = format!("{:.0} {}", total as f64 / MIB, style.t("MiB", "МиБ"));
    let card = style
        .box_()
        .child(
            div()
                .flex()
                .justify_between()
                .child("Parakeet TDT v3")
                .child(style.muted(size)),
        )
        .child(style.muted(desktop.model_root.to_string_lossy().into_owned()));
    match &desktop.model_state {
        ModelState::Checking => {
            card.child(style.muted(style.t("Verifying downloaded model…", "Проверяем модель…")))
        }
        ModelState::Ready => {
            card.child(style.muted(style.t("Verified local model", "Локальная модель проверена")))
        }
        ModelState::Downloading => {
            let cancel_requested = desktop
                .prepare_cancel
                .as_ref()
                .is_some_and(|cancel| cancel.load(super::Ordering::Acquire));
            let progress = format!(
                "{} {:.0} / {:.0} {}",
                style.t("Downloaded", "Загружено"),
                current as f64 / MIB,
                total as f64 / MIB,
                style.t("MiB", "МиБ"),
            );
            card.child(style.muted(progress))
                .when(!cancel_requested, |card| {
                    card.child(style.control(
                        cx,
                        "cancel-download",
                        style.t("Cancel", "Отменить"),
                        false,
                        SetupWindow::cancel_model,
                    ))
                })
                .when(cancel_requested, |card| {
                    card.child(style.muted(style.t("Cancelling…", "Отменяем загрузку…")))
                })
        }
        ModelState::DownloadNeeded => card.child(style.control(
            cx,
            "download",
            style.t(
                "Download or resume model",
                "Загрузить или продолжить загрузку",
            ),
            true,
            |view, cx| view.prepare_model(true, cx),
        )),
        ModelState::Failed(error) => card.child(style.muted(error.clone())).child(style.control(
            cx,
            "retry-download",
            style.t("Retry model preparation", "Повторить подготовку модели"),
            true,
            |view, cx| view.prepare_model(true, cx),
        )),
    }
}

fn render_sources(desktop: &Desktop, style: Style, cx: &Context<SetupWindow>) -> Div {
    let audio = &desktop.settings.preferences.audio;
    let off = style.t("Off", "Выкл.");
    let default = style.t("Windows default", "По умолчанию в Windows");
    let mic = if audio.microphone_enabled {
        match audio.microphone_device_uid.as_deref() {
            Some(id) => desktop
                .microphones
                .iter()
                .find(|device| device.id == id)
                .map_or(
                    style.t(
                        "Selected device unavailable",
                        "Выбранное устройство недоступно",
                    ),
                    |device| device.name.as_str(),
                ),
            None => default,
        }
    } else {
        off
    };
    let application = match (audio.system_audio_enabled, audio.system_scope) {
        (false, _) => off,
        (true, SystemAudioScope::AllSystemAudio) => {
            style.t("All system audio", "Весь системный звук")
        }
        (true, SystemAudioScope::Application) => audio
            .application_bundle_id
            .as_deref()
            .and_then(|id| desktop.applications.iter().find(|app| app.id == id))
            .map_or(
                style.t(
                    "Selected application unavailable",
                    "Выбранное приложение недоступно",
                ),
                |app| app.name.as_str(),
            ),
    };

    let mut card = style
        .box_()
        .child(style.control(
            cx,
            "choose-mic",
            format!("{} · {mic}", style.source_name(AudioSource::LocalUser)),
            false,
            |view, cx| {
                view.toggle_chooser(SourceChooser::Microphone, cx);
            },
        ))
        .child(style.control(
            cx,
            "choose-app",
            format!(
                "{} · {application}",
                style.source_name(AudioSource::SystemAudio)
            ),
            false,
            |view, cx| {
                view.toggle_chooser(SourceChooser::Application, cx);
            },
        ));

    if let Some(chooser) = desktop.chooser {
        card = match chooser {
            SourceChooser::Microphone => card
                .child(style.control(cx, "mic-off", off, false, |view, cx| {
                    view.choose_microphone(false, None, cx)
                }))
                .child(
                    style.control(cx, "mic-default", default, false, |view, cx| {
                        view.choose_microphone(true, None, cx)
                    }),
                )
                .children(desktop.microphones.iter().map(|device| {
                    let id = device.id.clone();
                    style.control(
                        cx,
                        SharedString::from(format!("mic-device:{id}")),
                        device.name.clone(),
                        false,
                        move |view, cx| {
                            view.choose_microphone(true, Some(id.clone()), cx);
                        },
                    )
                })),
            SourceChooser::Application => card
                .child(style.control(cx, "loopback-off", off, false, |view, cx| {
                    view.choose_system(None, false, cx)
                }))
                .child(style.control(
                    cx,
                    "loopback-all",
                    style.t("All system audio", "Весь системный звук"),
                    false,
                    |view, cx| {
                        view.choose_system(None, true, cx);
                    },
                ))
                .children(desktop.applications.iter().map(|app| {
                    let id = app.id.clone();
                    let label = if desktop
                        .applications
                        .iter()
                        .filter(|source| source.name.eq_ignore_ascii_case(&app.name))
                        .count()
                        > 1
                    {
                        id.clone()
                    } else {
                        app.name.clone()
                    };
                    style.control(
                        cx,
                        SharedString::from(format!("audio-app:{id}")),
                        label,
                        false,
                        move |view, cx| {
                            view.choose_system(Some(id.clone()), false, cx);
                        },
                    )
                })),
        };
        card = if desktop.sources_busy {
            card.child(style.muted(style.t("Looking for sources…", "Ищем источники звука…")))
        } else {
            card.child(style.control(
                cx,
                "refresh-sources",
                style.t("Refresh sources", "Обновить список"),
                false,
                SetupWindow::reload_sources,
            ))
        };
    }
    card
}

fn render_meeting(live: &LiveMeeting, style: Style, cx: &Context<SetupWindow>) -> Div {
    let status = &live.status;
    let elapsed = status.elapsed_seconds.max(0.0) as u64;
    let phase = match status.phase {
        SessionPhase::Preparing => style.t("Starting audio…", "Подключаем звук…"),
        SessionPhase::Running
            if status
                .sources
                .values()
                .any(|source| *source == SourceStatus::Running) =>
        {
            style.t("Listening", "Слушаю")
        }
        SessionPhase::Paused => style.t("Paused", "Пауза"),
        SessionPhase::Stopping => style.t("Ending…", "Завершаем…"),
        _ => style.t("No active sources", "Нет активных источников"),
    };
    let pause_label = if status.phase == SessionPhase::Paused {
        style.t("Resume", "Продолжить")
    } else {
        style.t("Pause", "Пауза")
    };
    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_xl()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(phase),
                )
                .child(format!("{:02}:{:02}", elapsed / 60, elapsed % 60)),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_3()
                .children(AudioSource::ALL.into_iter().map(|source| {
                    style.muted(format!(
                        "{} · {}",
                        style.source_name(source),
                        style.source_status(status.sources.get(&source)),
                    ))
                })),
        )
        .when_some(status.error.clone(), |element, error| {
            element.child(style.muted(error))
        })
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .when(
                    matches!(status.phase, SessionPhase::Running | SessionPhase::Paused),
                    |actions| {
                        actions.child(style.control(
                            cx,
                            "pause",
                            pause_label,
                            false,
                            SetupWindow::toggle_pause,
                        ))
                    },
                )
                .when(
                    live.transcript
                        .segments
                        .iter()
                        .any(|segment| segment.finality == TranscriptFinality::Final),
                    |actions| {
                        actions.child(style.control(
                            cx,
                            "save-transcript",
                            style.t("Save transcript", "Сохранить транскрипт"),
                            false,
                            SetupWindow::save_transcript,
                        ))
                    },
                )
                .child(style.control(
                    cx,
                    "end",
                    style.t("End meeting", "Завершить встречу"),
                    true,
                    SetupWindow::end_meeting,
                )),
        )
        .child(
            style
                .box_()
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(style.t("Transcript", "Транскрипт")),
                )
                .when(live.transcript.segments.is_empty(), |card| {
                    card.child(style.muted(style.t("Waiting for speech…", "Ожидаем речь…")))
                })
                .children(live.transcript.segments.iter().map(|segment| {
                    div()
                        .id(SharedString::from(segment.id.raw_value().to_string()))
                        .child(style.muted(style.source_name(segment.source)))
                        .child(
                            div()
                                .when(segment.finality == TranscriptFinality::Partial, |line| {
                                    line.text_color(rgb(style.muted))
                                })
                                .child(segment.text.clone()),
                        )
                })),
        )
}
