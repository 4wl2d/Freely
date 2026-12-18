//! Expanded meeting layout, transcript and End confirmation. Compact mode
//! shares the same status labels and command handlers.
mod compact;
mod toolbar;
use super::languages::{render_answer_language, render_whisper_language};
use super::meeting_answer::render_answer;
use super::Style;
use crate::windows_app::accessibility::{
    end_control, Frame as AccessibilityFrame, Target as AccessibilityTarget,
};
use crate::windows_app::presentation::{self, can_present};
use crate::windows_app::{
    context_settings, screen_context, AnswerLanguageOwner, CloudAudio, LiveMeeting, MeetingFile,
    SetupWindow, SourceAction,
};
pub(super) use compact::render_compact_meeting;
use freely_app::{AudioInputLevel, SessionStatusSlice};
use freely_core::{AudioSource, SessionPhase, SourceStatus, TranscriptFinality};
use freely_desktop::meeting_export::{panel_entries, Entry};
use freely_desktop::scene_trace::{self, TextScene};
use gpui::{div, prelude::*, rgb, Context, Div, FontWeight, SharedString};
pub(super) use toolbar::toolbar;

impl Style {
    fn source_status(self, status: Option<&SourceStatus>) -> &'static str {
        match status {
            Some(SourceStatus::Preparing) => self.t("Starting…", "Подключается…"),
            Some(SourceStatus::Running) => self.t("Listening", "Слушаю"),
            Some(SourceStatus::Paused) => self.t("Paused", "Пауза"),
            Some(SourceStatus::Failed(_)) => self.t("Unavailable", "Недоступен"),
            _ => self.t("Off", "Выкл."),
        }
    }

    fn source_activity(
        self,
        status: &SessionStatusSlice,
        source: AudioSource,
    ) -> (&'static str, Option<&'static str>) {
        let lifecycle_status = status.sources.get(&source);
        let level = status
            .input_levels
            .get(&source)
            .filter(|_| lifecycle_status == Some(&SourceStatus::Running));
        match level {
            Some(AudioInputLevel::Waiting) => (self.t("Awaiting audio", "Ждём звук"), None),
            Some(AudioInputLevel::NoAudio) => {
                let action = match source {
                    AudioSource::LocalUser => self.t(
                        "Check that the microphone is unmuted.",
                        "Проверьте, включён ли микрофон.",
                    ),
                    AudioSource::SystemAudio => self.t(
                        "Play sound in the meeting app.",
                        "Включите звук в приложении встречи.",
                    ),
                };
                (self.t("No audio", "Нет звука"), Some(action))
            }
            Some(AudioInputLevel::Quiet) => {
                let action = match source {
                    AudioSource::LocalUser => self.t(
                        "Move closer or raise the microphone level.",
                        "Подойдите ближе или увеличьте уровень микрофона.",
                    ),
                    AudioSource::SystemAudio => self.t(
                        "Raise playback volume in the meeting app.",
                        "Увеличьте громкость в приложении встречи.",
                    ),
                };
                (self.t("Quiet", "Тихо"), Some(action))
            }
            Some(AudioInputLevel::Low) => (self.t("Low level", "Низкий уровень"), None),
            Some(AudioInputLevel::Medium) => (self.t("Medium level", "Средний уровень"), None),
            Some(AudioInputLevel::High) => (self.t("High level", "Высокий уровень"), None),
            None => (self.source_status(lifecycle_status), None),
        }
    }

    fn meeting_phase(self, status: &SessionStatusSlice) -> &'static str {
        match status.phase {
            SessionPhase::Preparing => self.t("Starting audio…", "Подключаем звук…"),
            SessionPhase::Running
                if status.sources.values().any(|s| *s == SourceStatus::Running) =>
            {
                self.t("Listening", "Слушаю")
            }
            SessionPhase::Recovering => self.t("Reconnecting audio…", "Восстанавливаем звук…"),
            SessionPhase::Paused => self.t("Paused", "Пауза"),
            SessionPhase::Stopping => self.t("Ending…", "Завершаем…"),
            _ => self.t("No active sources", "Нет активных источников"),
        }
    }
}

fn elapsed_label(status: &SessionStatusSlice) -> String {
    let elapsed = status.elapsed_seconds.max(0.0) as u64;
    format!("{:02}:{:02}", elapsed / 60, elapsed % 60)
}

pub(super) fn render_meeting(
    live: &LiveMeeting,
    view: &SetupWindow,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    if live.confirm_end {
        return render_end_confirmation(live, accessibility, style, cx);
    }
    let status = &live.status;
    let cloud_status = if live.cloud_audio == CloudAudio::Revoked {
        Some(style.t(
            "Cloud audio stopped. Start a new meeting to share audio again.",
            "Отправка звука остановлена. Чтобы снова отправлять звук, начните новую встречу.",
        ))
    } else if live.cloud_audio == CloudAudio::Revoking {
        Some(style.t("Stopping cloud audio…", "Останавливаем отправку звука…"))
    } else {
        None
    };
    div()
        .flex()
        .flex_col()
        .gap_2()
        .when_some(
            view.display_share.as_ref().and_then(|owner| owner.notice),
            |panel, notice| panel.child(style.muted(super::display_privacy_notice(style, notice))),
        )
        .when(!live.saving, |panel| match view.context_settings.as_ref() {
            Some(settings) => panel.child(context_settings::render(settings, style, cx)),
            None if live.preferences_open => {
                panel.child(render_preferences(live, view, accessibility, style, cx))
            }
            None => panel,
        })
        .when(
            can_present(status)
                && (live.presentation.picker.is_some()
                    || live.presentation.error.is_some()
                    || live.presentation.status(cx).is_some()),
            |panel| {
                panel.child(presentation::render_controls(
                    live,
                    view.privacy_status().enabled,
                    style,
                    accessibility,
                    cx,
                ))
            },
        )
        .when(
            screen_context::active(status.phase)
                && (live.screen_control.automatic() || live.screen_control.blocks_questions()),
            |panel| panel.child(screen_context::render(live, style, accessibility, cx)),
        )
        .when_some(cloud_status, |panel, label| {
            panel.child(style.muted(label).when_some(accessibility, |row, frame| {
                row.relative().child(frame.marker(
                    AccessibilityTarget::CloudSpeechStatus,
                    label.into(),
                    None,
                ))
            }))
        })
        .when(live.can_revoke_cloud_speech(), |panel| {
            let label = style.t("Stop sending audio", "Остановить отправку звука");
            panel.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(style.muted(style.t("Cloud transcription", "Облачная расшифровка")))
                    .child(style.meeting_panel_button(
                        cx,
                        accessibility,
                        AccessibilityTarget::RevokeCloudSpeech,
                        "revoke-cloud-speech",
                        label,
                        false,
                    )),
            )
        })
        .child(render_audio(live, accessibility, style, cx))
        .when_some(status.error.clone(), |element, error| {
            element.child(style.muted(error))
        })
        .child(render_answer(live, accessibility, style, cx))
        .child(render_transcript(live, accessibility, style, cx))
}

fn render_preferences(
    live: &LiveMeeting,
    view: &SetupWindow,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    style
        .card()
        .p_3()
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .child(style.t("Meeting preferences", "Параметры встречи")),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_1()
                .text_sm()
                .when(
                    live.has_answers && !live.screen_control.blocks_questions(),
                    |row| {
                        row.child(style.setup_control(
                            cx,
                            accessibility,
                            AccessibilityTarget::OpenShortcuts,
                            "change-live-hint-shortcut",
                            style.t("Interface and shortcuts", "Интерфейс и клавиши"),
                            false,
                        ))
                    },
                )
                .child(style.meeting_panel_button(
                    cx,
                    accessibility,
                    AccessibilityTarget::OpenMeetingContext,
                    "configure-meeting-context",
                    style.t("Context and instructions", "Контекст и инструкции"),
                    false,
                )),
        )
        .when_some(view.next_answer_language(), |panel, (session, saved)| {
            panel.child(render_answer_language(
                AnswerLanguageOwner::Meeting(session),
                saved,
                accessibility,
                style,
                cx,
            ))
        })
        .when_some(
            view.next_whisper_language(),
            |panel, (session, model, saved)| {
                panel.child(render_whisper_language(
                    saved,
                    Some((session, model)),
                    accessibility,
                    style,
                    cx,
                ))
            },
        )
}

fn render_audio(
    live: &LiveMeeting,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let status = &live.status;
    div()
        .flex()
        .flex_wrap()
        .text_sm()
        .gap_2()
        .children(AudioSource::ALL.into_iter().map(|source| {
            let (activity, advice) = style.source_activity(status, source);
            let label = format!("{} · {activity}", style.source_name(source));
            let (id, target, activity_target) = match source {
                AudioSource::LocalUser => (
                    "microphone",
                    AccessibilityTarget::MicrophoneControl,
                    AccessibilityTarget::CompactMicrophone,
                ),
                AudioSource::SystemAudio => (
                    "system-audio",
                    AccessibilityTarget::ComputerAudioControl,
                    AccessibilityTarget::CompactComputerAudio,
                ),
            };
            let command = live.status.session_id.zip(live.source_action(source));
            let row = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_1()
                .when_some(command, |row, (session, action)| {
                    let revision = status.interruption_revision;
                    let (en, ru) = action.name(source);
                    let title = style.t(en, ru);
                    let short = match (source, action) {
                        (AudioSource::LocalUser, SourceAction::Pause) => {
                            style.t("Pause mic", "Пауза микрофона")
                        }
                        (AudioSource::LocalUser, SourceAction::Resume) => {
                            style.t("Resume mic", "Включить микрофон")
                        }
                        (AudioSource::LocalUser, SourceAction::Retry) => {
                            style.t("Retry mic", "Вернуть микрофон")
                        }
                        (AudioSource::SystemAudio, SourceAction::Pause) => {
                            style.t("Pause PC audio", "Пауза звука ПК")
                        }
                        (AudioSource::SystemAudio, SourceAction::Resume) => {
                            style.t("Resume PC audio", "Включить звук ПК")
                        }
                        (AudioSource::SystemAudio, SourceAction::Retry) => {
                            style.t("Retry PC audio", "Вернуть звук ПК")
                        }
                    };
                    row.child(
                        style
                            .control(cx, id, short, false, move |view, _| {
                                view.control_source(session, source, action, revision);
                            })
                            .when_some(accessibility, |button, frame| {
                                button
                                    .relative()
                                    .child(frame.marker(target, title.into(), None))
                            }),
                    )
                })
                .child(
                    style
                        .muted(if command.is_some() {
                            activity.to_owned()
                        } else {
                            label.clone()
                        })
                        .when_some(accessibility, |level, frame| {
                            level
                                .relative()
                                .child(frame.marker(activity_target, label, None))
                        }),
                );
            div()
                .flex()
                .flex_col()
                .child(row)
                .when_some(advice, |group, advice| group.child(style.muted(advice)))
        }))
}

fn render_transcript(
    live: &LiveMeeting,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    style
        .card()
        .p_3()
        .child(
            div()
                .flex()
                .flex_wrap()
                .text_sm()
                .gap_1()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(style.t("Transcript", "Транскрипт")),
                )
                .when(
                    live.can_jump_to_latest() && live.transcript_selection.is_none(),
                    |row| {
                        row.child(style.meeting_panel_button(
                            cx,
                            accessibility,
                            AccessibilityTarget::SelectTranscript,
                            "select-transcript",
                            style.t("Select text", "Выделить"),
                            false,
                        ))
                    },
                )
                .when(
                    !live.saving && live.can_export(MeetingFile::Transcript),
                    |row| {
                        row.child(style.meeting_panel_button(
                            cx,
                            accessibility,
                            AccessibilityTarget::SaveTranscript,
                            "save-transcript",
                            style.t("Save…", "Сохранить…"),
                            false,
                        ))
                    },
                )
                .when(live.can_jump_to_latest(), |row| {
                    row.child(style.meeting_panel_button(
                        cx,
                        accessibility,
                        AccessibilityTarget::JumpToLatest,
                        "jump-to-latest",
                        style.t("Jump to latest", "К последней реплике"),
                        false,
                    ))
                }),
        )
        .when_some(live.transcript_selection.as_ref(), |card, selection| {
            let label = style.t(
                "Selection · Jump to latest to return to live text",
                "Выделение · «К последней реплике» вернёт текущий текст",
            );
            card.child(style.muted(label)).child(
                div()
                    .id("transcript-selection")
                    .child(selection.clone())
                    .when_some(accessibility, |row, frame| {
                        row.relative().child(frame.marker(
                            AccessibilityTarget::Transcript,
                            label.into(),
                            Some(selection.read(cx).value().into()),
                        ))
                    }),
            )
        })
        .when(live.transcript_selection.is_none(), |card| {
            card.when(!live.can_export(MeetingFile::Transcript), |card| {
                card.child(style.muted(style.t("Waiting for speech…", "Ожидаем речь…")))
            })
            .when(live.transcript.context_limited, |card| {
                card.child(style.muted(style.t(
                    "Older conversation may have been evicted.",
                    "Часть предыдущих реплик могла быть удалена.",
                )))
            })
            .children(panel_entries(&live.transcript).map(|entry| {
                let label = entry.label(style.language);
                let title = style.t("Transcript", "Транскрипт");
                let Entry::Speech(segment) = entry else {
                    return style
                        .muted(label.clone())
                        .when_some(accessibility, |row, frame| {
                            row.relative().child(frame.marker(
                                AccessibilityTarget::Transcript,
                                title.into(),
                                Some(label),
                            ))
                        })
                        .into_any_element();
                };
                let scene = (!segment.text.is_empty()).then_some(TextScene::Transcript {
                    segment_id: segment.id.raw_value(),
                    revision: segment.revision,
                    final_text: segment.finality == TranscriptFinality::Final,
                });
                div()
                    .id(SharedString::from(segment.id.raw_value().to_string()))
                    .child(style.muted(label.clone()))
                    .child(
                        div()
                            .when(segment.finality == TranscriptFinality::Partial, |line| {
                                line.text_color(rgb(style.muted))
                            })
                            .child(scene_trace::observe(segment.text.clone(), scene)),
                    )
                    .when_some(accessibility, |row, frame| {
                        row.relative().child(frame.marker(
                            AccessibilityTarget::Transcript,
                            title.into(),
                            Some(format!("{label}\n{}", segment.text)),
                        ))
                    })
                    .into_any_element()
            }))
        })
}

fn render_end_confirmation(
    live: &LiveMeeting,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let card = style.card().child(
        div()
            .text_xl()
            .font_weight(FontWeight::SEMIBOLD)
            .child(style.t("End meeting", "Завершить встречу")),
    );
    if live.saving {
        let saving = style.t("Saving the meeting file…", "Сохраняем файл встречи…");
        return card.child(style.window_feedback(saving, accessibility));
    }
    let choices = [
        (
            AccessibilityTarget::EndSaveTranscriptText,
            style.t("Save transcript as TXT", "Сохранить транскрипт в TXT"),
        ),
        (
            AccessibilityTarget::EndSaveTranscriptMarkdown,
            style.t(
                "Save transcript as Markdown",
                "Сохранить транскрипт в Markdown",
            ),
        ),
        (
            AccessibilityTarget::EndSaveSummaryText,
            style.t("Save summary as TXT", "Сохранить итоги в TXT"),
        ),
        (
            AccessibilityTarget::EndSaveSummaryMarkdown,
            style.t("Save summary as Markdown", "Сохранить итоги в Markdown"),
        ),
    ];
    let end = style.t("End without saving", "Завершить без сохранения");
    let stay = style.t("Continue meeting", "Продолжить встречу");
    card.children(
        choices
            .into_iter()
            .enumerate()
            .filter_map(|(index, (target, label))| {
                let (kind, _) = target.meeting_export()?;
                live.can_export(kind).then(|| {
                    style
                        .window_control(
                            cx,
                            ("end-export", index),
                            label,
                            false,
                            end_control(live, target),
                        )
                        .when_some(accessibility, |button, frame| {
                            button
                                .relative()
                                .child(frame.marker(target, label.into(), None))
                        })
                })
            }),
    )
    .child(
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .pt_2()
            .border_t_1()
            .border_color(rgb(style.outline))
            .child(
                style
                    .window_control(
                        cx,
                        "end-continue",
                        stay,
                        true,
                        end_control(live, AccessibilityTarget::ContinueMeeting),
                    )
                    .when_some(accessibility, |button, frame| {
                        button.relative().child(frame.marker(
                            AccessibilityTarget::ContinueMeeting,
                            stay.into(),
                            None,
                        ))
                    }),
            )
            .child(div().flex_1())
            .child(
                style.destructive(
                    style
                        .window_control(
                            cx,
                            "end-discard",
                            end,
                            false,
                            end_control(live, AccessibilityTarget::EndWithoutSaving),
                        )
                        .when_some(accessibility, |button, frame| {
                            button.relative().child(frame.marker(
                                AccessibilityTarget::EndWithoutSaving,
                                end.into(),
                                None,
                            ))
                        }),
                ),
            ),
    )
}
