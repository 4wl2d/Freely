//! Rendered, selected and accessible text share the same UTF-8 byte offsets.
use super::audio::meeting_timer;
use super::{presentation, PanelView};
use crate::appearance::colors;
use crate::native::meeting_accessibility::{Frame as AccessibilityFrame, Target};
use crate::view::text;
use freely_desktop::scene_trace::TextScene;
use freely_mac_host::protocol::{
    MeetingAudioSource, MeetingLanguage, SessionSnapshot, TranscriptDetail, TranscriptLine,
};
use gpui::{div, prelude::*, rgb, Context, Div, Stateful};
use uuid::Uuid;

impl PanelView {
    pub(super) fn render_answer(
        &self,
        body: Stateful<Div>,
        language: MeetingLanguage,
        accessibility: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let tr = |english, russian| text(language, english, russian);
        let answer = if self.session.answer.is_empty() {
            tr("Answers appear here.", "Здесь появятся ответы.").to_string()
        } else {
            self.session.answer.clone()
        };
        let accessible_answer =
            accessibility.filter(|_| self.session_running && !self.session.answer.is_empty());
        let answer_scene = self
            .session
            .answer_scene
            .as_ref()
            .filter(|_| !self.session.answer.is_empty())
            .and_then(|sample| {
                Some(TextScene::Answer {
                    generation_id: Uuid::parse_str(&sample.generation_id).ok()?,
                    completed: sample.completed,
                })
            });
        let status = if self.session.answer_controls.frozen {
            let (en, ru) = freely_desktop::answer_actions::frozen_status(
                self.session.answer_controls.new_answer_available,
            );
            Some(tr(en, ru))
        } else {
            answer_status(&self.session)
        };
        let status_line = |status: &str| {
            let label = match status {
                "Completed" => tr("Completed", "Готово"),
                "Streaming" => tr("Streaming", "Ответ поступает"),
                "Waiting for response" => tr("Waiting for response", "Ждём ответ"),
                _ => status,
            };
            div()
                .flex_none()
                .text_sm()
                .text_color(rgb(colors().muted))
                .relative()
                .when_some(accessibility, |row, frame| {
                    row.child(frame.marker(
                        Target::AnswerStatus,
                        tr("Answer status", "Статус ответа").into(),
                        Some(label.to_owned()),
                    ))
                })
                .child(label.to_owned())
        };
        let complete = status == Some("Completed") && self.uses_large_text();
        body.when_some(
            self.presentation_status()
                .filter(|_| self.presentation_picker.is_open()),
            |body, status| {
                body.child(presentation::render(
                    &self.presentation_picker,
                    status,
                    self.capture_privacy,
                    language,
                    accessibility,
                    cx,
                ))
            },
        )
        .when_some(status.filter(|_| !complete), |body, status| {
            body.child(status_line(status))
        })
        .child(
            div()
                .relative()
                .when_some(accessible_answer, |view, accessibility| {
                    view.child(accessibility.marker(
                        Target::Answer,
                        tr("Answer", "Ответ").into(),
                        Some(answer.clone()),
                    ))
                })
                .child(if self.session.answer.is_empty() {
                    div().child(answer)
                } else {
                    self.selectable_text(answer, 0, answer_scene, cx)
                }),
        )
        .when_some(status.filter(|_| complete), |body, status| {
            body.child(status_line(status))
        })
        .when_some(
            presentation::answer_control(
                &self.presentation_picker,
                self.presentation_status(),
                self.presentation_answer_id(),
                language,
                accessibility,
                cx,
            ),
            |body, approve| body.child(approve),
        )
    }

    pub(super) fn render_transcript(
        &self,
        body: Stateful<Div>,
        language: MeetingLanguage,
        accessibility: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let tr = |english, russian| text(language, english, russian);
        let lines = &self.session.transcript;
        let empty = tr(
            "Transcript appears as people speak.",
            "Здесь появятся реплики участников.",
        );
        let excerpt = div().flex().flex_col().flex_none().gap_2().relative();
        let mut text = String::new();
        let excerpt = if lines.is_empty() {
            text.push_str(empty);
            excerpt.child(empty)
        } else {
            excerpt.children(lines.iter().map(|line| {
                let (heading, heading_start, speech_start) = append_line(&mut text, line, language);
                let scene = line
                    .scene
                    .as_ref()
                    .filter(|_| !line.text.is_empty())
                    .and_then(|sample| {
                        Some(TextScene::Transcript {
                            segment_id: Uuid::parse_str(&sample.segment_id).ok()?,
                            revision: sample.revision,
                            final_text: sample.final_text,
                        })
                    });
                div()
                    .flex_none()
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(colors().muted))
                            .child(self.selectable_text(heading, heading_start, None, cx)),
                    )
                    .when(!line.text.is_empty(), |row| {
                        row.child(self.selectable_text(line.text.clone(), speech_start, scene, cx))
                    })
            }))
        };
        body.child(excerpt.when_some(
            accessibility.filter(|_| self.session_running),
            |body, frame| {
                body.child(frame.marker(
                    Target::Transcript,
                    tr("Transcript", "Транскрипт").into(),
                    Some(text),
                ))
            },
        ))
    }
}

fn transcript_heading(line: &TranscriptLine, language: MeetingLanguage) -> String {
    let Some(timing) = line.timing else {
        return line.source.clone();
    };
    let tr = |english, russian| text(language, english, russian);
    let source = match timing.source {
        MeetingAudioSource::Microphone => tr("Microphone", "Микрофон"),
        MeetingAudioSource::SystemAudio => tr("Meeting audio", "Звук встречи"),
    };
    let start = meeting_timer(timing.start_seconds);
    match timing.detail {
        TranscriptDetail::Interim => {
            format!("{source} · {start} · {}", tr("Interim", "Промежуточно"))
        }
        TranscriptDetail::Final => format!("{source} · {start}"),
        TranscriptDetail::Gap {
            end_seconds,
            lost_tenths,
        } => format!(
            "{source} · {start}–{} · {} ({}.{:01} {})",
            meeting_timer(end_seconds),
            tr("Audio gap", "Пропуск аудио"),
            lost_tenths / 10,
            lost_tenths % 10,
            tr("s", "с"),
        ),
    }
}

/// Shape each heading once. Offsets come from the exact buffer copied to the
/// clipboard and VoiceOver, including localized headings and paragraph breaks.
fn append_line(
    text: &mut String,
    line: &TranscriptLine,
    language: MeetingLanguage,
) -> (String, usize, usize) {
    if !text.is_empty() {
        text.push_str("\n\n");
    }
    let heading = transcript_heading(line, language);
    let heading_start = text.len();
    text.push_str(&heading);
    if !line.text.is_empty() {
        text.push('\n');
    }
    let speech_start = text.len();
    text.push_str(&line.text);
    (heading, heading_start, speech_start)
}

pub(super) fn transcript_text(lines: &[TranscriptLine], language: MeetingLanguage) -> String {
    let mut text = String::new();
    for line in lines {
        append_line(&mut text, line, language);
    }
    text
}

pub(super) fn answer_status(session: &SessionSnapshot) -> Option<&str> {
    let status = session.generation_status.as_str();
    let shown_in_banner = session.error.as_deref().is_some_and(|error| {
        // The host may prefix an end-timeout warning to the answer error.
        error == status
            || error
                .strip_suffix(status)
                .is_some_and(|prefix| prefix.ends_with('\n'))
    });
    (!status.is_empty() && status != "Idle" && !shown_in_banner).then_some(status)
}

#[test]
fn selected_byte_offsets_match_the_voiceover_transcript_across_blank_and_unicode_lines() {
    let line = |source: &str, text: &str| TranscriptLine {
        source: source.into(),
        text: text.into(),
        timing: None,
        scene: None,
    };
    let lines = [
        line("Микрофон", "Добрый день"),
        line("Gap", ""),
        line("Meeting", "👍🏿 Привет"),
    ];
    let mut rendered = String::new();
    for line in &lines {
        let (heading, heading_start, speech_start) =
            append_line(&mut rendered, line, MeetingLanguage::Russian);
        assert_eq!(
            &rendered[heading_start..heading_start + heading.len()],
            line.source
        );
        assert_eq!(&rendered[speech_start..], line.text);
    }
    assert_eq!(rendered, transcript_text(&lines, MeetingLanguage::Russian));
    assert_eq!(
        rendered,
        "Микрофон\nДобрый день\n\nGap\n\nMeeting\n👍🏿 Привет"
    );
}
