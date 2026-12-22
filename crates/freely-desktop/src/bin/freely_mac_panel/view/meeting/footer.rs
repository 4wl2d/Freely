//! The footer in the water: the transport, the two sides of the call, where
//! audio goes, and End. The compact strip draws the same controls as icons.
use super::measure::{text_width, HEADING, SEMIBOLD};
use super::{MeetingFix, PanelView};
use crate::appearance::{theme, PANEL_INSET};
use crate::native::meeting_accessibility::{
    ControlState, Frame as AccessibilityFrame, MeetingPanelControl, Target,
};
use crate::view::audio::{
    audio_activity, source_activity, source_name, source_side, sources_summary, SourceSide,
};
use crate::view::reading::speaker;
use crate::view::text;
use crate::Message;
use freely_desktop::audio_actions::SourceAction;
use freely_desktop::icons::{icon_sized, Icon};
use freely_desktop::kit::{self, Role, Size, States};
use freely_desktop::theme::{space, text as type_scale, weight};
use freely_mac_host::protocol::{
    MeetingAudioAction, MeetingAudioSource, MeetingLanguage, ShellAction,
};
use gpui::{div, prelude::*, px, rems, rgb, Context, Div, Pixels, Stateful};

const SOURCES: [MeetingAudioSource; 2] = [
    MeetingAudioSource::Microphone,
    MeetingAudioSource::SystemAudio,
];

/// How the cloud control names where the audio goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum CloudWords {
    Icon,
    Provider,
    Short,
    Sentence,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EndWords {
    Icon,
    Short,
    Long,
}

/// What the footer has room for. It gives up, in order: End's long label, the
/// cloud control's sentence, the names of the sources, the transport's word
/// and End's own. That audio goes out, and where to, is said longest: a name
/// alone comes after them, and an icon last. Nothing wraps and no label is cut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FooterFit {
    cloud: CloudWords,
    sources: bool,
    end: EndWords,
    transport: bool,
}

/// The words of a footer.
struct FooterWords<'a> {
    /// Resume, the longer word of the transport. None once this meeting
    /// hears nothing more, so there is nothing to pause.
    transport: Option<&'a str>,
    /// None in the preview fixture, which has no sources.
    sources: Option<[&'a str; 2]>,
    /// The sentence, its short form and the service's name, while audio
    /// leaves the Mac.
    cloud: Option<[String; 3]>,
    end: (&'a str, &'a str),
}

const ORDER: [FooterFit; 8] = {
    let all = FooterFit {
        cloud: CloudWords::Sentence,
        sources: true,
        end: EndWords::Long,
        transport: true,
    };
    let end = FooterFit {
        end: EndWords::Short,
        ..all
    };
    let cloud = FooterFit {
        cloud: CloudWords::Short,
        ..end
    };
    let unnamed = FooterFit {
        sources: false,
        ..cloud
    };
    let transport = FooterFit {
        transport: false,
        ..unnamed
    };
    let least = FooterFit {
        end: EndWords::Icon,
        ..transport
    };
    let provider = FooterFit {
        cloud: CloudWords::Provider,
        ..least
    };
    let icons = FooterFit {
        cloud: CloudWords::Icon,
        ..provider
    };
    [all, end, cloud, unnamed, transport, least, provider, icons]
};

/// The place of the transport. Resume is the large primary of a paused
/// meeting, and Pause keeps its room, so pausing moves nothing.
fn transport_place(worded: bool, rem: f32, resume: &str) -> f32 {
    if worded {
        3.375 * rem + space::S + 2. + SEMIBOLD * HEADING * text_width(resume, rem)
    } else {
        Size::Large.height().0 * rem
    }
}

fn footer_width(fit: FooterFit, rem: f32, words: &FooterWords) -> f32 {
    let regular = Size::Regular.height().0 * rem;
    // A regular button: its padding, border, icon and word.
    let labelled = |word: &str| 2.625 * rem + space::S + 2. + text_width(word, rem);
    let transport = words
        .transport
        .map_or(0., |resume| transport_place(fit.transport, rem, resume));
    let sources: f32 = words
        .sources
        .iter()
        .flatten()
        .map(|word| {
            space::S
                + if fit.sources {
                    2.25 * rem + space::S + text_width(word, rem)
                } else {
                    regular
                }
        })
        .sum();
    let cloud = words
        .cloud
        .as_ref()
        .map_or(0., |[sentence, short, provider]| {
            space::S
                + match fit.cloud {
                    CloudWords::Sentence => labelled(sentence),
                    CloudWords::Short => labelled(short),
                    CloudWords::Provider => labelled(provider),
                    CloudWords::Icon => regular,
                }
        });
    let end = match fit.end {
        EndWords::Long => labelled(words.end.0),
        EndWords::Short => labelled(words.end.1),
        EndWords::Icon => regular,
    };
    transport + sources + cloud + space::S + end
}

fn fit_footer(room: f32, rem: f32, words: &FooterWords) -> FooterFit {
    ORDER
        .into_iter()
        .find(|fit| footer_width(*fit, rem, words) <= room)
        .unwrap_or(ORDER[ORDER.len() - 1])
}

/// End's long and short labels. The preview fixture ends without a
/// confirmation, so its labels have no ellipsis.
fn end_words(language: MeetingLanguage, preview: bool) -> (&'static str, &'static str) {
    let tr = |en, ru| text(language, en, ru);
    if preview {
        (
            tr("End meeting", "Завершить встречу"),
            tr("End", "Завершить"),
        )
    } else {
        (
            tr("End meeting…", "Завершить встречу…"),
            tr("End…", "Завершить…"),
        )
    }
}

/// How the transport is drawn: with or without its word.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Look {
    Icon,
    Words,
}

impl PanelView {
    /// The service that receives meeting audio for cloud transcription,
    /// when the saved setup names one.
    pub(in crate::view) fn cloud_provider(&self) -> Option<&'static str> {
        self.cloud_speech
            .saved
            .as_ref()
            .map(|saved| saved.provider.label())
    }

    /// The cloud transcription state in a few words: "Cloud: Deepgram", or
    /// "Cloud transcription" when no service is known.
    pub(in crate::view) fn cloud_label(&self, language: MeetingLanguage) -> String {
        match (self.cloud_provider(), language) {
            (Some(provider), MeetingLanguage::English) => format!("Cloud: {provider}"),
            (Some(provider), MeetingLanguage::Russian) => format!("Облако: {provider}"),
            (None, _) => text(language, "Cloud transcription", "Облачная расшифровка").to_owned(),
        }
    }

    /// Where the call's audio goes: a sentence, its short form and the name
    /// alone.
    fn cloud_words(&self, language: MeetingLanguage) -> [String; 3] {
        let provider = self.cloud_provider();
        let name = provider.unwrap_or(text(language, "the cloud", "облако"));
        let alone = provider.unwrap_or(text(language, "Cloud", "Облако"));
        let [sentence, short] = match language {
            MeetingLanguage::Russian => [format!("Звук уходит в {name}"), format!("Звук: {name}")],
            _ => [
                format!("Sending audio to {name}"),
                format!("Audio to {name}"),
            ],
        };
        [sentence, short, alone.to_owned()]
    }

    /// The compact strip's cloud control.
    pub(in crate::view) fn cloud_chip(
        &self,
        language: MeetingLanguage,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        self.cloud_control(language, CloudWords::Icon, Size::Small, frame, cx)
    }

    /// Audio leaves the Mac. Pressing it reviews stopping.
    fn cloud_control(
        &self,
        language: MeetingLanguage,
        words: CloudWords,
        size: Size,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let theme = theme();
        let [sentence, short, provider] = self.cloud_words(language);
        let available = self
            .meeting_audio_control(MeetingAudioAction::RevokeCloudSpeech)
            .is_some();
        let mut tip = sentence.clone();
        // Only offer what pressing actually does right now.
        if available {
            tip.push('\n');
            tip.push_str(text(
                language,
                "Press to stop sending it.",
                "Нажмите, чтобы остановить отправку.",
            ));
        }
        let button = match words {
            CloudWords::Icon => kit::icon_button("cloud-speech", Icon::Cloud),
            CloudWords::Provider => kit::button("cloud-speech", provider).icon(Icon::Cloud),
            CloudWords::Short => kit::button("cloud-speech", short).icon(Icon::Cloud),
            CloudWords::Sentence => kit::button("cloud-speech", sentence.clone()).icon(Icon::Cloud),
        };
        let control = MeetingPanelControl::ReviewStopCloudAudio;
        button
            .role(Role::Quiet)
            .size(size)
            .truncate()
            .disabled(!available)
            .build(theme)
            .min_w(size.height())
            .tooltip(kit::tooltip(theme, tip))
            .relative()
            .when(available, |button| {
                button.on_click(cx.listener(move |view, _, _, _| {
                    let _ = view.send.send(control.message());
                }))
            })
            .when_some(frame, |button, frame| {
                if available {
                    let stop = text(
                        language,
                        "Stop sending audio…",
                        "Остановить отправку звука…",
                    );
                    button.child(frame.meeting_panel_marker_with_state(
                        format!("{sentence}. {stop}"),
                        control,
                        None,
                        ControlState::button(),
                    ))
                } else {
                    let (en, ru) = self.transport_blocker();
                    button.child(frame.marker(
                        Target::CloudSpeech,
                        sentence,
                        Some(text(language, en, ru).to_owned()),
                    ))
                }
            })
    }

    /// Pause or resume the whole meeting. Its visible word stays "Pause".
    fn transport_control(
        &self,
        language: MeetingLanguage,
        look: Look,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let theme = theme();
        let tr = |en, ru| text(language, en, ru);
        let paused = self.session.is_paused();
        let (glyph, label, accessible) = if paused {
            (
                Icon::Play,
                tr("Resume", "Продолжить"),
                tr("Resume meeting", "Продолжить встречу"),
            )
        } else {
            (
                Icon::Pause,
                tr("Pause", "Пауза"),
                tr("Pause meeting", "Пауза встречи"),
            )
        };
        let button = |disabled: bool| {
            let button = match look {
                Look::Words => kit::button("pause", label).icon(glyph),
                Look::Icon => kit::icon_button("pause", glyph),
            };
            // Going on is the one thing to do in a paused meeting.
            let (role, size) = match look {
                _ if paused => (Role::Primary, Size::Large),
                _ => (Role::Secondary, Size::Regular),
            };
            button.role(role).size(size).disabled(disabled).build(theme)
        };
        if self.preparation.is_none() {
            // The preview fixture has no session identity to check.
            let send = self.send.clone();
            return button(false)
                .tooltip(kit::tooltip(theme, accessible))
                .on_click(move |_, _, _| {
                    let _ = send.send(Message::Action(ShellAction::TogglePause));
                });
        }
        let action = if paused {
            MeetingAudioAction::Resume
        } else {
            MeetingAudioAction::Pause
        };
        let control = self.meeting_audio_control(action);
        let reason = control.is_none().then(|| {
            let (en, ru) = self.transport_blocker();
            tr(en, ru)
        });
        self.bind_control(
            button(control.is_none()).tooltip(kit::tooltip(
                theme,
                reason.map_or_else(
                    || accessible.to_owned(),
                    |reason| format!("{accessible}\n{reason}"),
                ),
            )),
            accessible,
            match (control, reason) {
                (Some(control), _) => Ok(MeetingPanelControl::Audio(control)),
                (None, reason) => Err((
                    if paused {
                        Target::MeetingResume
                    } else {
                        Target::MeetingPause
                    },
                    reason.unwrap_or_default(),
                )),
            },
            frame,
            cx,
        )
    }

    /// End opens the confirmation, where the choice that loses something is
    /// red. Its accessible name always has the full words.
    fn end_button(
        &self,
        language: MeetingLanguage,
        words: EndWords,
        size: Size,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let theme = theme();
        let (accessible, short) = end_words(language, false);
        let button = match words {
            EndWords::Icon => kit::icon_button("end", Icon::End),
            EndWords::Short => kit::button("end", short).icon(Icon::End),
            EndWords::Long => kit::button("end", accessible).icon(Icon::End),
        }
        .size(size)
        .role(Role::Quiet)
        .icon_ink(theme.palette.danger)
        .build(theme)
        .tooltip(kit::tooltip(theme, accessible));
        self.bind_control(button, accessible, Ok(MeetingPanelControl::End), frame, cx)
    }

    /// What pressing the switch of `source` does, or why it does nothing now.
    fn source_deed(
        &self,
        source: MeetingAudioSource,
        control: Option<MeetingPanelControl>,
    ) -> (&'static str, &'static str) {
        match control {
            Some(MeetingPanelControl::RetryAudio(_)) => SourceAction::Retry.name(source),
            Some(MeetingPanelControl::OpenFix(_)) => {
                ("Open System Settings", "Открыть Системные настройки")
            }
            Some(MeetingPanelControl::Audio(control))
                if matches!(control.action, MeetingAudioAction::ResumeSource(_)) =>
            {
                // One side of a paused meeting takes the meeting with it and
                // leaves the other side paused.
                match source {
                    _ if !self.session.is_paused() => SourceAction::Resume.name(source),
                    MeetingAudioSource::Microphone => (
                        "Resume with the microphone only",
                        "Продолжить только с микрофоном",
                    ),
                    MeetingAudioSource::SystemAudio => (
                        "Resume with meeting audio only",
                        "Продолжить только со звуком встречи",
                    ),
                }
            }
            Some(_) => SourceAction::Pause.name(source),
            None => self.source_blocker(source),
        }
    }

    /// One side of the call. The word and the icon's colour are those of
    /// its bars above or below the waterline. Pressing it turns the side off
    /// and on, or opens the way out of its trouble.
    fn source_switch(
        &self,
        source: MeetingAudioSource,
        named: bool,
        language: MeetingLanguage,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let theme = theme();
        let p = theme.palette;
        let tr = |(en, ru): (&'static str, &'static str)| text(language, en, ru);
        let side = source_side(self, source);
        let word = speaker(source, language);
        let microphone = source == MeetingAudioSource::Microphone;
        let id = if microphone {
            "source-microphone"
        } else {
            "source-meeting-audio"
        };
        let (on, off) = if microphone {
            (Icon::Microphone, Icon::MicrophoneOff)
        } else {
            (Icon::CallAudio, Icon::CallAudioOff)
        };
        let own = if microphone { p.accent } else { p.voice };
        let toggle = self
            .session
            .source_action(source)
            .and_then(|action| self.meeting_audio_control(action))
            .map(MeetingPanelControl::Audio);
        // A side in trouble opens its fix: a new try when there is one, or
        // the page of System Settings.
        let control = match side {
            SourceSide::Trouble(_) => self
                .meeting_audio_retry_control(source)
                .map(MeetingPanelControl::RetryAudio)
                .or_else(|| {
                    let fix = if microphone {
                        MeetingFix::Microphone
                    } else {
                        MeetingFix::CallAudio
                    };
                    self.offers_fix(fix)
                        .then_some(MeetingPanelControl::OpenFix(fix))
                }),
            _ => toggle,
        };
        let (glyph, tint, ink) = match side {
            SourceSide::On => (on, own, p.ink),
            SourceSide::Off => (off, p.muted, p.muted),
            SourceSide::Trouble(_) => (Icon::Warning, p.warning, p.ink),
        };
        let word = match side {
            SourceSide::Trouble(trouble) => format!("{word}: {}", tr(trouble)),
            _ => word.to_owned(),
        };
        let deed = tr(self.source_deed(source, control));
        let mut tip = format!("{}\n{deed}", source_name(source, language));
        if let Some(hint) = crate::view::audio::quiet_hint(self, source, language) {
            tip.push('\n');
            tip.push_str(hint);
        }
        let focus = kit::focus_look(theme, None, p.control_hover, p.ink);
        let spoken = if side == SourceSide::Off {
            // "Off" or "Paused", as in the summary of both sides.
            let state = source_activity(&self.session, source);
            format!("{word} · {}", audio_activity(state, language))
        } else {
            word.clone()
        };
        let target = match (source, side) {
            (MeetingAudioSource::Microphone, SourceSide::Off) => Target::MicrophoneResume,
            (MeetingAudioSource::Microphone, _) => Target::MicrophonePause,
            (MeetingAudioSource::SystemAudio, SourceSide::Off) => Target::SystemAudioResume,
            (MeetingAudioSource::SystemAudio, _) => Target::SystemAudioPause,
        };
        let state = match side {
            SourceSide::Trouble(_) => ControlState::button(),
            _ => ControlState::check(side == SourceSide::On),
        };
        div()
            .id(id)
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .gap(px(space::S))
            .h(Size::Regular.height())
            .rounded(Size::Regular.height() / 2.)
            .map(|switch| {
                if named {
                    switch.px(rems(0.625))
                } else {
                    switch.w(Size::Regular.height())
                }
            })
            .text_size(type_scale::body())
            .font_weight(weight::CONTROL)
            .text_color(rgb(ink))
            .child(icon_sized(glyph, rems(1.)).text_color(rgb(tint)))
            .when(named, |switch| switch.child(word))
            .tooltip(kit::tooltip(theme, tip))
            .map(|switch| match control {
                Some(control) => switch
                    .tab_index(0)
                    .cursor_pointer()
                    .hovered(theme.control_hover_fill(), p.ink)
                    .focused(&focus)
                    .on_click(cx.listener(move |view, _, _, _| {
                        let _ = view.send.send(control.message());
                    })),
                None => kit::faded(theme, switch),
            })
            .when_some(frame, |switch, frame| {
                switch.child(match control {
                    Some(_) => frame
                        .settings_panel_marker(target, spoken, control, Some(deed), state)
                        .into_any_element(),
                    None => frame
                        .marker(target, spoken, Some(deed.to_owned()))
                        .into_any_element(),
                })
            })
    }

    pub(super) fn footer(
        &self,
        language: MeetingLanguage,
        width: Pixels,
        frame: Option<&AccessibilityFrame>,
        cx: &Context<Self>,
    ) -> Div {
        let theme = theme();
        let tr = |en, ru| text(language, en, ru);
        let scale = self.text_scale();
        let bar = kit::footer(scale, PANEL_INSET);
        if !self.session_running {
            let send = self.send.clone();
            return bar.child(
                kit::button("start", tr("Start", "Начать"))
                    .role(Role::Primary)
                    .size(Size::Large)
                    .icon(Icon::Play)
                    .build(theme)
                    .on_click(move |_, _, _| {
                        let _ = send.send(Message::Action(ShellAction::Start));
                    }),
            );
        }
        let preview = self.preparation.is_none();
        let cloud = self.session.cloud_speech_active && !self.session.cloud_speech_revoked;
        let end = end_words(language, preview);
        let troubled = SOURCES.map(|source| {
            let word = speaker(source, language);
            match source_side(self, source) {
                SourceSide::Trouble((en, ru)) => format!("{word}: {}", tr(en, ru)),
                _ => word.to_owned(),
            }
        });
        let resume = tr("Resume", "Продолжить");
        let hears = !self.session.cloud_speech_revoked;
        let fit = fit_footer(
            f32::from(width) - 2. * PANEL_INSET,
            16. * scale,
            &FooterWords {
                transport: hears.then_some(resume),
                sources: (!preview).then(|| [troubled[0].as_str(), troubled[1].as_str()]),
                cloud: cloud.then(|| self.cloud_words(language)),
                end,
            },
        );
        let sources = (!preview).then(|| {
            div()
                .relative()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(space::S))
                .children(
                    SOURCES
                        .map(|source| self.source_switch(source, fit.sources, language, frame, cx)),
                )
                .when_some(frame, |row, frame| {
                    row.child(frame.marker(
                        Target::MeetingSources,
                        tr("Audio sources", "Источники звука").into(),
                        Some(sources_summary(self, language)),
                    ))
                })
        });
        let end = if preview {
            let send = self.send.clone();
            let long = fit.end == EndWords::Long;
            kit::button("end", if long { end.0 } else { end.1 })
                .role(Role::Quiet)
                .icon(Icon::End)
                .icon_ink(theme.palette.danger)
                .build(theme)
                .on_click(move |_, _, _| {
                    let _ = send.send(Message::Action(ShellAction::End));
                })
        } else {
            self.end_button(language, fit.end, Size::Regular, frame, cx)
        };
        let look = if fit.transport {
            Look::Words
        } else {
            Look::Icon
        };
        let place = transport_place(fit.transport, 16. * scale, resume);
        let controls = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(space::S))
            .when(hears, |controls| {
                controls.child(
                    div()
                        .flex()
                        .flex_none()
                        .min_w(px(place))
                        .child(self.transport_control(language, look, frame, cx)),
                )
            })
            .children(sources)
            .when(cloud, |controls| {
                controls.child(self.cloud_control(language, fit.cloud, Size::Regular, frame, cx))
            });
        // End stands apart from them, always at the same edge of the page.
        bar.justify_between().child(controls).child(end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LANGUAGES: [MeetingLanguage; 2] = [MeetingLanguage::English, MeetingLanguage::Russian];

    fn words(language: MeetingLanguage, cloud: bool) -> FooterWords<'static> {
        let tr = |en, ru| text(language, en, ru);
        FooterWords {
            transport: Some(tr("Resume", "Продолжить")),
            sources: Some(SOURCES.map(|source| speaker(source, language))),
            cloud: cloud.then(|| {
                [
                    tr("Sending audio to Deepgram", "Звук уходит в Deepgram"),
                    tr("Audio to Deepgram", "Звук: Deepgram"),
                    "Deepgram",
                ]
                .map(str::to_owned)
            }),
            end: end_words(language, false),
        }
    }

    #[test]
    fn the_footer_fits_every_window_language_and_text_size() {
        for language in LANGUAGES {
            for size in [100u16, 125, 150, 175, 200] {
                let scale = f32::from(size) / 100.;
                for width in [520., 720., 1000.] {
                    for cloud in [false, true] {
                        let words = words(language, cloud);
                        let room = width - 2. * PANEL_INSET;
                        let fit = fit_footer(room, 16. * scale, &words);
                        let used = footer_width(fit, 16. * scale, &words);
                        assert!(
                            used <= room,
                            "{language:?} {size}% {width} cloud {cloud}: {fit:?} needs {used}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn pausing_moves_nothing_in_the_footer() {
        for language in LANGUAGES {
            let tr = |en, ru| text(language, en, ru);
            for scale in [1., 1.5, 2.] {
                let rem = 16. * scale;
                let place = transport_place(true, rem, tr("Resume", "Продолжить"));
                // Pause is a regular button in the body size.
                let pause = 2.625 * rem + space::S + 2. + text_width(tr("Pause", "Пауза"), rem);
                assert!(pause <= place, "{language:?} {scale}");
            }
        }
    }

    #[test]
    fn a_side_of_a_paused_meeting_is_off_and_says_what_pressing_it_does() {
        use freely_mac_host::protocol::{AudioSourceActivity, SessionSnapshot, SessionStatus};
        let session = |status, activity| SessionSnapshot {
            status,
            diagnostics_session_id: Some(uuid::Uuid::new_v4().to_string()),
            capture_ready: true,
            microphone_activity: activity,
            system_audio_activity: activity,
            ..SessionSnapshot::default()
        };
        let read = |session: SessionSnapshot| {
            let view = crate::view::tests::active_panel(session);
            SOURCES.map(|source| {
                let control = view
                    .session
                    .source_action(source)
                    .and_then(|action| view.meeting_audio_control(action))
                    .map(MeetingPanelControl::Audio);
                (
                    source_side(&view, source),
                    view.source_deed(source, control).0,
                )
            })
        };
        let heard = session(SessionStatus::Running, AudioSourceActivity::High);
        assert_eq!(
            read(heard),
            [
                (SourceSide::On, "Pause microphone"),
                (SourceSide::On, "Pause meeting audio"),
            ]
        );
        let muted = session(SessionStatus::Running, AudioSourceActivity::Paused);
        assert_eq!(
            read(muted),
            [
                (SourceSide::Off, "Resume microphone"),
                (SourceSide::Off, "Resume meeting audio"),
            ]
        );
        // Nothing is recorded now, and pressing one side records that side.
        let paused = session(SessionStatus::Paused, AudioSourceActivity::Paused);
        assert_eq!(
            read(paused),
            [
                (SourceSide::Off, "Resume with the microphone only"),
                (SourceSide::Off, "Resume with meeting audio only"),
            ]
        );
    }

    #[test]
    fn the_default_window_names_everything_that_matters() {
        for language in LANGUAGES {
            let fit = fit_footer(688., 16., &words(language, false));
            assert_eq!(
                (fit.sources, fit.end),
                (true, EndWords::Long),
                "{language:?}"
            );
            // Cloud transcription says that audio goes out before others lose
            // their words.
            let cloud = fit_footer(688., 16., &words(language, true));
            assert!(cloud.sources && cloud.transport, "{language:?}");
            assert!(cloud.cloud >= CloudWords::Short, "{language:?}");
        }
        // The smallest window keeps the names of both sides in English.
        assert!(fit_footer(488., 16., &words(MeetingLanguage::English, false)).sources);
    }

    #[test]
    fn more_room_never_takes_words_away() {
        for language in LANGUAGES {
            let words = words(language, true);
            for rem in [16., 20., 24., 28., 32.] {
                let place = |width: f32| {
                    let fit = fit_footer(width, rem, &words);
                    ORDER.iter().position(|shape| *shape == fit).unwrap()
                };
                for width in (300..1500).step_by(20) {
                    assert!(place(width as f32 + 20.) <= place(width as f32));
                }
            }
        }
    }
}
