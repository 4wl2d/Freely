//! The meeting's own controls in the water: the transport, the two sides of
//! the call, where audio goes, the meeting's preferences and End.
use super::fill::{late, Parts};
use super::state::Side;
use super::Page;
use crate::windows_app::accessibility::Target;
use crate::windows_app::meeting_layout::{Fix, Step};
use crate::windows_app::view::style::{faded, unavailable};
use crate::windows_app::{CloudAudio, SourceAction};
use freely_app::AudioInputLevel;
use freely_core::{AudioSource, SessionPhase};
use freely_desktop::icons::{icon_sized, Icon};
use freely_desktop::kit::{self, BorderTint, Role, Size, States};
use freely_desktop::page::{words_width, INSET, PANEL_INSET};
use freely_desktop::theme::{space, text, weight};
use gpui::{div, prelude::*, px, rems, rgb, Div, IntoElement, Rgba, Stateful, Window};

/// How the cloud control names where the audio goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum CloudWords {
    Icon,
    Provider,
    Short,
    Sentence,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EndWords {
    Icon,
    Short,
    Long,
}

/// What the water has room for. That the call leaves this PC is worth more
/// than what the icons and Actions say as well, so it gives up, in order:
/// End's long label, the preferences, the long sentence of the cloud control,
/// the names of the sources, the transport's word, End's own and only then
/// the word for the sound. Large text in the smallest window takes the small
/// icons of the strip. Nothing wraps or is cut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Fit {
    cloud: CloudWords,
    sources: bool,
    end: EndWords,
    transport: bool,
    preferences: bool,
    small: bool,
}

impl Fit {
    fn size(self) -> Size {
        if self.small {
            Size::Small
        } else {
            Size::Regular
        }
    }

    fn gap(self) -> f32 {
        if self.small {
            // The padding of the icons keeps them apart.
            0.
        } else {
            space::S
        }
    }
}

const ORDER: [Fit; 11] = {
    let all = Fit {
        cloud: CloudWords::Sentence,
        sources: true,
        end: EndWords::Long,
        transport: true,
        preferences: true,
        small: false,
    };
    let end = Fit {
        end: EndWords::Short,
        ..all
    };
    let named = Fit {
        preferences: false,
        ..end
    };
    let cloud = Fit {
        cloud: CloudWords::Short,
        ..named
    };
    // Without the names there may be room for the preferences again.
    let unnamed = Fit {
        sources: false,
        preferences: true,
        ..cloud
    };
    let alone = Fit {
        preferences: false,
        ..unnamed
    };
    let transport = Fit {
        transport: false,
        ..alone
    };
    let least = Fit {
        end: EndWords::Icon,
        ..transport
    };
    let provider = Fit {
        cloud: CloudWords::Provider,
        ..least
    };
    let icons = Fit {
        cloud: CloudWords::Icon,
        ..provider
    };
    let small = Fit {
        small: true,
        ..icons
    };
    [
        all, end, named, cloud, unnamed, alone, transport, least, provider, icons, small,
    ]
};

/// The two ends of the water never come closer: the page keeps a place for
/// words between them.
const APART: f32 = 2. * space::M + INSET + space::S;

/// The widths of the words that stand in the water, in points on screen.
#[derive(Clone, Copy, Debug, Default)]
struct Widths {
    rem: f32,
    /// The longer word of the transport in its larger size. None once this
    /// meeting hears nothing more, so there is nothing to pause.
    transport: Option<f32>,
    sources: [f32; 2],
    /// The sentence, its short form and the service's name, while audio
    /// leaves this PC.
    cloud: Option<[f32; 3]>,
    end: [f32; 2],
}

/// The place of the transport. Resume is the large primary of a paused
/// meeting, and Pause keeps its room, so pausing moves nothing.
fn transport_place(word: Option<f32>, rem: f32) -> f32 {
    match word {
        Some(word) => 3.375 * rem + space::S + 2. + word,
        None => Size::Large.height().0 * rem,
    }
}

fn width(fit: Fit, words: &Widths) -> f32 {
    let rem = words.rem;
    let gap = fit.gap();
    let icon = fit.size().height().0 * rem;
    // A regular button: its padding, border, icon and word.
    let labelled = |word: f32| 2.625 * rem + space::S + 2. + word;
    let transport = words.transport.map_or(0., |word| {
        gap + if fit.small {
            icon
        } else {
            transport_place(fit.transport.then_some(word), rem)
        }
    });
    let sources: f32 = words
        .sources
        .iter()
        .map(|word| {
            if fit.sources {
                2.25 * rem + space::S + word
            } else {
                icon
            }
        })
        .sum();
    let cloud = words.cloud.map_or(0., |[sentence, short, provider]| {
        gap + match fit.cloud {
            CloudWords::Sentence => labelled(sentence),
            CloudWords::Short => labelled(short),
            CloudWords::Provider => labelled(provider),
            CloudWords::Icon => icon,
        }
    });
    let end = match fit.end {
        EndWords::Long => labelled(words.end[0]),
        EndWords::Short => labelled(words.end[1]),
        EndWords::Icon => icon,
    };
    let preferences = if fit.preferences { icon + gap } else { 0. };
    transport + sources + gap + cloud + APART + preferences + end
}

fn fit(room: f32, words: &Widths) -> Fit {
    ORDER
        .into_iter()
        .find(|fit| width(*fit, words) <= room)
        .unwrap_or(ORDER[ORDER.len() - 1])
}

/// The way to end, in full and short.
pub(super) const END: [(&str, &str); 2] = [
    ("End meeting…", "Завершить встречу…"),
    ("End…", "Завершить…"),
];

/// The left and the right end of the water. Both choose the same fit.
pub(super) fn controls(parts: &Parts) -> (impl IntoElement, impl IntoElement) {
    let audio = late(parts.clone(), |page, window| {
        let fit = page.water_fit(window);
        page.audio(fit, window)
    });
    let end = late(parts.clone(), |page, window| {
        let fit = page.water_fit(window);
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(space::S))
            .children(fit.preferences.then(|| page.preferences_button()).flatten())
            .child(page.end_button(fit.end, fit.size()))
    });
    (audio, end)
}

impl Page<'_> {
    /// The service that receives the sound of the meeting.
    pub(super) fn cloud_provider(self) -> Option<&'static str> {
        let settings = &self.view.desktop.as_ref()?.settings;
        settings
            .cloud_speech
            .as_ref()
            .map(|cloud| cloud.provider.label())
    }

    /// Where the call's audio goes: a sentence, its short form and the name
    /// alone.
    fn cloud_words(self) -> [String; 3] {
        let provider = self.cloud_provider();
        let name = provider.unwrap_or(self.style.t("the cloud", "облако"));
        let alone = provider.unwrap_or(self.style.t("Cloud", "Облако"));
        let [sentence, short] = if self.style.russian() {
            [format!("Звук уходит в {name}"), format!("Звук: {name}")]
        } else {
            [
                format!("Sending audio to {name}"),
                format!("Audio to {name}"),
            ]
        };
        [sentence, short, alone.to_owned()]
    }

    /// The name of a side with a word for its trouble.
    fn source_word(self, source: AudioSource) -> String {
        let word = super::reading::speaker(source, self.style.russian());
        match self.live.side(source) {
            Side::Trouble((en, ru)) => format!("{word}: {}", self.style.t(en, ru)),
            _ => word.to_owned(),
        }
    }

    fn sends_audio(self) -> bool {
        !self.live.broke_off()
            && matches!(
                self.live.cloud_audio,
                CloudAudio::Sharing | CloudAudio::Revoking
            )
    }

    fn water_fit(self, window: &mut Window) -> Fit {
        let mut body = |word: String| words_width(word.into(), text::body(), window);
        let mut words = Widths {
            rem: 16. * self.room.scale,
            transport: None,
            sources: AudioSource::ALL.map(|source| body(self.source_word(source))),
            cloud: self
                .sends_audio()
                .then(|| self.cloud_words().map(&mut body)),
            end: END.map(|(en, ru)| body(self.style.t(en, ru).to_owned())),
        };
        if !self.live.hears_no_more() {
            let resume = self.style.t("Resume", "Продолжить");
            words.transport = Some(words_width(resume.into(), text::heading(), window));
        }
        let room = f32::from(window.viewport_size().width) - 2. * PANEL_INSET;
        fit(room, &words)
    }

    fn audio(self, fit: Fit, window: &mut Window) -> Div {
        let rem = 16. * self.room.scale;
        let resume = self.style.t("Resume", "Продолжить");
        let place = if fit.small {
            0.
        } else {
            let word = fit
                .transport
                .then(|| words_width(resume.into(), text::heading(), window));
            transport_place(word, rem)
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(fit.gap()))
            .when(!self.live.hears_no_more(), |row| {
                row.child(
                    div()
                        .flex()
                        .flex_none()
                        .min_w(px(place))
                        .child(self.transport(fit.transport, fit.small)),
                )
            })
            .children(
                AudioSource::ALL.map(|source| self.source_switch(source, fit.sources, fit.small)),
            )
            .when(self.sends_audio(), |row| {
                row.child(self.cloud_control(fit.cloud, fit.size()))
            })
    }

    /// Audio leaves this PC. Pressing it asks whether to stop that.
    pub(super) fn cloud_control(self, words: CloudWords, size: Size) -> Stateful<Div> {
        let theme = self.style.theme;
        let [sentence, short, provider] = self.cloud_words();
        let shown = match words {
            CloudWords::Icon => None,
            CloudWords::Provider => Some(provider),
            CloudWords::Short => Some(short),
            CloudWords::Sentence => Some(sentence.clone()),
        };
        let id = "revoke-cloud-speech";
        let button = match &shown {
            None => kit::icon_button(id, Icon::Cloud),
            Some(shown) => kit::button(id, shown.clone()).icon(Icon::Cloud),
        }
        .role(Role::Quiet)
        .size(size);
        let stop = self
            .style
            .t("Stop sending audio…", "Остановить отправку звука…");
        // The words that are drawn come first in the name. The strip has only
        // the icon, which is named by what it does.
        let name = match shown {
            None => stop.to_owned(),
            Some(shown) => format!("{shown}. {stop}"),
        };
        let press = self.style.t(
            "Press to stop sending it.",
            "Нажмите, чтобы остановить отправку.",
        );
        if !self.live.can_revoke_cloud_speech() {
            let reason = self
                .style
                .t("Stopping cloud audio…", "Останавливаем отправку звука…");
            return self.waiting(button, Target::RevokeCloudSpeech, &sentence, reason);
        }
        let tip = if words == CloudWords::Icon {
            format!("{stop}\n{sentence}")
        } else {
            format!("{sentence}\n{press}")
        };
        self.command(button, Target::RevokeCloudSpeech, &name, None)
            .tooltip(kit::tooltip(theme, tip))
    }

    /// Pause or resume the whole meeting. Going on is the one thing to do in
    /// a paused meeting, so Resume is its primary.
    pub(super) fn transport(self, words: bool, small: bool) -> Stateful<Div> {
        let theme = self.style.theme;
        let status = &self.live.status;
        let paused = status.phase == SessionPhase::Paused;
        let (target, name, glyph) = if paused {
            (
                Target::ResumeMeeting,
                self.style.t("Resume", "Продолжить"),
                Icon::Play,
            )
        } else {
            (
                Target::PauseMeeting,
                self.style.t("Pause", "Пауза"),
                Icon::Pause,
            )
        };
        let button = if words {
            kit::button("pause", name).icon(glyph)
        } else {
            kit::icon_button("pause", glyph)
        };
        let (role, size) = match (paused, small) {
            (true, false) => (Role::Primary, Size::Large),
            (true, true) => (Role::Primary, Size::Small),
            (false, false) => (Role::Secondary, Size::Regular),
            (false, true) => (Role::Quiet, Size::Small),
        };
        let button = button.role(role).size(size);
        let Some((session, phase)) = status.session_id.zip(self.live.pause_control_phase()) else {
            let reason = self.style.t(
                "Available while the meeting is listening",
                "Доступно, пока идёт встреча",
            );
            return self.waiting(button, target, name, reason);
        };
        let revision = status.interruption_revision;
        let button = self.act_once(button.build(theme), move |view, window, _| {
            view.invoke_meeting_audio(session, phase, revision, window);
        });
        self.named(button, target, name)
            .tooltip(kit::tooltip(theme, name))
    }

    /// End opens the page that asks what to keep. Its accessible name always
    /// has the full words.
    pub(super) fn end_button(self, words: EndWords, size: Size) -> Stateful<Div> {
        let theme = self.style.theme;
        let [name, short] = END.map(|(en, ru)| self.style.t(en, ru));
        let button = match words {
            EndWords::Icon => kit::icon_button("end", Icon::End),
            EndWords::Short => kit::button("end", short).icon(Icon::End),
            EndWords::Long => kit::button("end", name).icon(Icon::End),
        }
        .size(size)
        .role(Role::Quiet)
        .icon_ink(theme.palette.danger);
        self.tool(button, Target::OfferEndMeeting, name)
    }

    /// Settings of this meeting: the shortcut, its notes and its language.
    fn preferences_button(self) -> Option<Stateful<Div>> {
        if !self.view.can_open_meeting_actions() {
            return None;
        }
        let button = kit::icon_button("meeting-preferences", Icon::Settings).size(Size::Regular);
        let name = self.style.t("Meeting preferences", "Параметры встречи");
        Some(self.tool(button, Target::OpenMeetingPreferences, name))
    }

    /// What pressing the switch of a side does.
    fn source_deed(
        self,
        source: AudioSource,
        action: SourceAction,
    ) -> (&'static str, &'static str) {
        if action != SourceAction::Resume || self.live.status.phase != SessionPhase::Paused {
            return action.name(source);
        }
        // One side of a paused meeting takes the meeting with it and leaves
        // the other side paused.
        match source {
            AudioSource::LocalUser => (
                "Resume with the microphone only",
                "Продолжить только с микрофоном",
            ),
            AudioSource::SystemAudio => (
                "Resume with meeting audio only",
                "Продолжить только со звуком встречи",
            ),
        }
    }

    /// What to try while a side has not delivered any sound yet.
    fn quiet_hint(self, source: AudioSource) -> Option<&'static str> {
        let status = &self.live.status;
        if self.live.side(source) == Side::Off {
            return None;
        }
        let level = status.input_levels.get(&source)?;
        let heard = self
            .live
            .transcript
            .segments
            .iter()
            .any(|segment| segment.source == source);
        match (source, level) {
            (AudioSource::LocalUser, AudioInputLevel::NoAudio | AudioInputLevel::Quiet)
                if !heard =>
            {
                Some(self.style.t(
                    "Say something and check that the microphone is on.",
                    "Скажите что-нибудь и проверьте, включён ли микрофон.",
                ))
            }
            (AudioSource::SystemAudio, AudioInputLevel::NoAudio) => Some(self.style.t(
                "Play sound in the meeting app and check its volume.",
                "Включите звук в приложении встречи и проверьте громкость.",
            )),
            _ => None,
        }
    }

    /// One side of the call. The word and the icon's colour are those of its
    /// bars above or below the waterline. Pressing it turns the side off and
    /// on, or opens the way out of its trouble.
    pub(super) fn source_switch(
        self,
        source: AudioSource,
        named: bool,
        small: bool,
    ) -> Stateful<Div> {
        let theme = self.style.theme;
        let p = theme.palette;
        let status = &self.live.status;
        let side = self.live.side(source);
        let microphone = source == AudioSource::LocalUser;
        let (id, target, level) = if microphone {
            (
                "microphone",
                Target::MicrophoneControl,
                Target::CompactMicrophone,
            )
        } else {
            (
                "system-audio",
                Target::ComputerAudioControl,
                Target::CompactComputerAudio,
            )
        };
        let (on, off) = if microphone {
            (Icon::Microphone, Icon::MicrophoneOff)
        } else {
            (Icon::CallAudio, Icon::CallAudioOff)
        };
        let own = if microphone { p.accent } else { p.voice };
        let (glyph, tint, ink) = match side {
            Side::On => (on, own, p.ink),
            Side::Off => (off, p.muted, p.muted),
            Side::Trouble(_) => (Icon::Warning, p.warning, p.ink),
        };
        let word = self.source_word(source);
        let command = status.session_id.zip(self.live.source_action(source));
        let [tint, ink] = [tint, ink].map(|color| match command {
            Some(_) => color,
            None => unavailable(color, theme),
        });
        // A silent side has nothing to connect again: Windows shows why.
        let fix = match (side, command) {
            (Side::Trouble(_), Some((_, SourceAction::Pause))) => Some(if microphone {
                Fix::Microphone
            } else {
                Fix::Sound
            }),
            _ => None,
        };
        let deed = match (fix, command) {
            (Some(_), _) => self
                .style
                .t("Open Windows settings", "Открыть Параметры Windows"),
            (None, Some((_, action))) => {
                let (en, ru) = self.source_deed(source, action);
                self.style.t(en, ru)
            }
            (None, None) if self.live.hears_no_more() => self.style.t(
                "Freely no longer hears this meeting",
                "Freely больше не слышит эту встречу",
            ),
            (None, None) => self.style.t("Not available right now", "Сейчас недоступно"),
        };
        let full = match source {
            AudioSource::LocalUser => self.style.source_name(source),
            AudioSource::SystemAudio => self
                .live
                .system_audio_name
                .as_deref()
                .unwrap_or_else(|| self.style.source_name(source)),
        };
        let activity = self.style.source_activity(status, source);
        let mut tip = format!("{full} · {activity}\n{deed}");
        if let Some(hint) = self.quiet_hint(source) {
            tip.push('\n');
            tip.push_str(hint);
        }
        let size = if small { Size::Small } else { Size::Regular };
        let focus = kit::focus_look(theme, None, p.control_hover, p.ink);
        // The words keep WindowText under the pointer, which may not lie on
        // Highlight. There the switch has an outline, clear while it rests.
        let system = theme.system_colors;
        let outline = if system { 1. } else { 0. };
        let switch = div()
            .id(id)
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .gap(px(space::S))
            .h(size.height())
            .rounded(size.height() / 2.)
            .map(|switch| {
                if named {
                    switch.px(px(10. * self.room.scale - outline))
                } else {
                    switch.w(size.height())
                }
            })
            .when(system, |switch| {
                let clear = Rgba {
                    a: 0.,
                    ..rgb(p.focus)
                };
                switch.border_1().border_tint(clear)
            })
            .text_size(text::body())
            .font_weight(weight::CONTROL)
            .text_color(rgb(ink))
            // System colours have one ink. With the keyboard it is that of
            // the words, on Highlight.
            .child(icon_sized(glyph, rems(1.)).when(!system, |icon| icon.text_color(rgb(tint))))
            .when(named, |switch| switch.child(word.clone()))
            .tooltip(kit::tooltip(theme, tip))
            // How the side is heard, beside the name of what a press does.
            .when_some(self.frame, |switch, frame| {
                switch.child(frame.marker(
                    level,
                    self.style.source_name(source).into(),
                    Some(format!("{full} · {activity}")),
                ))
            });
        let live = |switch: Stateful<Div>| {
            switch
                .tab_index(0)
                .cursor_pointer()
                .map(|switch| match system {
                    true => switch.hover(|style| style.border_color(rgb(p.focus))),
                    false => switch.hovered(theme.control_hover_fill(), p.ink),
                })
                .focused(&focus)
        };
        // The word that is drawn comes first in the name, so it can be said.
        let name = if named {
            format!("{word}. {deed}")
        } else {
            deed.to_owned()
        };
        match (fix, command) {
            (Some(fix), _) => self.step(live(switch), &name, Step::OpenFix(fix)),
            (None, Some((session, action))) => {
                let revision = status.interruption_revision;
                let switch = self.act(live(switch), move |view, _, _| {
                    view.control_source(session, source, action, revision);
                });
                self.named(switch, target, name)
            }
            (None, None) => faded(switch, theme),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// About as wide as the words are at 100%: English and Russian.
    fn words(russian: bool, cloud: bool, scale: f32) -> Widths {
        let [resume, you, others, sentence, sound, provider, long, short] = if russian {
            [96., 20., 96., 160., 108., 66., 150., 90.]
        } else {
            [58., 26., 45., 180., 124., 66., 98., 38.]
        }
        .map(|width| width * scale);
        Widths {
            rem: 16. * scale,
            transport: Some(resume),
            sources: [you, others],
            cloud: cloud.then_some([sentence, sound, provider]),
            end: [long, short],
        }
    }

    #[test]
    fn the_water_fits_every_window_language_and_text_size() {
        for russian in [false, true] {
            for (room, scale) in [
                (324., 1.),
                (324., 2.),
                (324., 2.25),
                (488., 1.),
                (488., 1.5),
                (648., 2.),
                (648., 2.25),
            ] {
                for cloud in [false, true] {
                    let words = words(russian, cloud, scale);
                    let fit = fit(room, &words);
                    assert!(
                        width(fit, &words) <= room,
                        "{russian} {room} {scale} {cloud}"
                    );
                }
            }
        }
    }

    #[test]
    fn where_the_sound_goes_outlasts_what_other_controls_say_too() {
        for russian in [false, true] {
            let at = |room| fit(room, &words(russian, true, 1.));
            // The window a meeting opens in, and the smallest one.
            assert!(at(648.).cloud >= CloudWords::Short, "{russian}");
            assert!(at(328.).cloud >= CloudWords::Provider, "{russian}");
            // Nothing else has words left before the sound loses its own.
            for room in (200..1200).step_by(4) {
                let fit = at(room as f32);
                if fit.cloud < CloudWords::Short {
                    assert!(fit.end == EndWords::Icon && !fit.sources && !fit.preferences);
                }
            }
        }
    }

    #[test]
    fn the_default_window_names_everything_and_words_only_come_back_with_room() {
        for russian in [false, true] {
            let fit = |room| super::fit(room, &words(russian, false, 1.));
            assert_eq!(fit(648.).end, EndWords::Long);
            assert!(fit(648.).sources && fit(648.).transport);
            let mut last = 0;
            for room in (300..1000).step_by(10) {
                let at = ORDER
                    .iter()
                    .position(|one| *one == fit(room as f32))
                    .unwrap();
                assert!(room == 300 || at <= last, "{russian} {room}");
                last = at;
            }
        }
    }
}
