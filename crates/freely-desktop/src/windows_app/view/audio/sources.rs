//! The two sides of a call: the microphone and what the computer plays.
//! The guide and Prepare show them side by side, Settings as two cards.
use super::super::feedback;
use super::super::setup::parts::{card, group, inset, Kind, Ui};
use super::super::{page, Style};
use crate::windows_app::accessibility::{Frame as AccessibilityFrame, Target};
use crate::windows_app::audio_choices::{app_kind, Action as AudioChoice, AppKind};
use crate::windows_app::{Desktop, SetupWindow, SourceChooser};
use freely_desktop::icons::{icon_sized, Icon};
use freely_desktop::kit::{self, Mark, Role, Size};
use freely_desktop::theme::{space, text, Tone};
use freely_storage::SystemAudioScope;
use gpui::{div, prelude::*, px, rems, rgb, Context, Div, SharedString, Stateful};

/// Entries shown before the rest, the chosen one among them, so the end of
/// the list is still on screen. One too many is shown rather than folded.
const FIRST: usize = 3;
/// The least width of a column in points at 100% text. Two of them share a
/// line where there is room.
const COLUMN: f32 = 220.;

/// Which entries are listed at once: the first ones, which are the ones
/// people call in, and always the chosen one.
fn shown_at_once(count: usize, chosen: Option<usize>) -> Vec<bool> {
    if count <= FIRST + 1 {
        return vec![true; count];
    }
    // A chosen one from further down takes the place of the last first one.
    let first = match chosen {
        Some(chosen) if chosen >= FIRST => FIRST - 1,
        _ => FIRST,
    };
    (0..count)
        .map(|index| index < first || chosen == Some(index))
        .collect()
}

/// The name of the chosen program, open or not.
fn app_label(desktop: &Desktop) -> Option<String> {
    let audio = &desktop.settings.preferences.audio;
    let id = audio.application_bundle_id.as_deref().filter(|_| {
        audio.system_audio_enabled && audio.system_scope == SystemAudioScope::Application
    })?;
    Some(desktop.sources.chosen_application_name(id))
}

/// Why the chosen microphone cannot be heard.
pub(in crate::windows_app::view) fn missing_microphone(
    desktop: &Desktop,
    style: Style,
) -> Option<&'static str> {
    let audio = &desktop.settings.preferences.audio;
    desktop
        .sources
        .microphone_missing(audio)
        .then(|| match audio.microphone_device_uid {
            Some(_) => style.t(
                "Your microphone isn't connected",
                "Ваш микрофон не подключён",
            ),
            None => style.t(
                "No microphone is connected",
                "Ни один микрофон не подключён",
            ),
        })
}

/// Why the chosen program cannot be heard.
pub(in crate::windows_app::view) fn missing_app(desktop: &Desktop, style: Style) -> Option<String> {
    let missing = desktop
        .sources
        .application_missing(&desktop.settings.preferences.audio);
    let app = app_label(desktop).filter(|_| missing)?;
    Some(match style.russian() {
        false => format!("{app} isn't open"),
        true => format!("{app} не открыт"),
    })
}

/// Why the search for sources failed. An unknown failure keeps its own text
/// for a support request.
pub(in crate::windows_app::view) fn search_failure(
    desktop: &Desktop,
    style: Style,
) -> Option<feedback::Feedback> {
    let mut failure = feedback::describe(desktop.sources.error.as_ref()?, style.russian());
    if failure.detail.is_some() {
        failure.title = style
            .t(
                "Freely couldn't look for microphones and apps.",
                "Не удалось найти микрофоны и приложения.",
            )
            .into();
    }
    Some(failure)
}

/// What the chosen sources will hear, in one sentence with real names. A
/// source that is missing or unknown says so in its own place, and the water
/// says that one has to be chosen.
fn guidance(desktop: &Desktop, style: Style) -> String {
    let audio = &desktop.settings.preferences.audio;
    let microphone = audio.microphone_enabled;
    let choose = style.t(
        "Your microphone, the app your call is in, or both.",
        "Ваш микрофон, приложение звонка или оба.",
    );
    if desktop.sources.error.is_some()
        || missing_microphone(desktop, style).is_some()
        || missing_app(desktop, style).is_some()
    {
        return choose.to_owned();
    }
    let everything =
        audio.system_audio_enabled && audio.system_scope == SystemAudioScope::AllSystemAudio;
    match (microphone, everything, app_label(desktop)) {
        (true, true, _) => style
            .t(
                "Freely will hear your microphone and everything this PC plays, including notifications.",
                "Freely услышит ваш микрофон и всё, что воспроизводит этот компьютер, включая уведомления.",
            )
            .to_owned(),
        (false, true, _) => style
            .t(
                "Freely will hear everything this PC plays, including notifications, but not you.",
                "Freely услышит всё, что воспроизводит этот компьютер, включая уведомления, но не вас.",
            )
            .to_owned(),
        (true, false, Some(app)) => match style.russian() {
            false => format!("Freely will hear your microphone and {app}."),
            true => format!("Freely услышит ваш микрофон и {app}."),
        },
        (false, false, Some(app)) => match style.russian() {
            false => format!("Freely will hear only {app}, not you."),
            true => format!("Freely услышит только {app}, но не вас."),
        },
        (true, false, None) => style
            .t(
                "Only you so far. Choose your call's app for the others.",
                "Слышно только вас. Выберите приложение звонка.",
            )
            .to_owned(),
        (false, false, None) => choose.to_owned(),
    }
}

/// Both sides of the call on a page of setup, under what they add up to.
/// `permission` is what the microphone still needs, so it stands under its
/// column.
pub(in crate::windows_app::view) fn audio_page(
    desktop: &Desktop,
    permission: Option<Div>,
    ui: Ui<'_>,
) -> Div {
    let named = |title, glyph, end, rows| page::Named {
        name: heading(title, glyph, end, ui).into_any_element(),
        rows,
    };
    let style = ui.style;
    let sides = page::Sides {
        lists: [
            named(
                microphone_title(style),
                Icon::You,
                None,
                microphones(desktop, ui).children(permission),
            ),
            named(
                meeting_title(style),
                Icon::Others,
                refresh(desktop, ui),
                programs(desktop, ui),
            ),
        ],
        least: COLUMN,
    };
    page::stack()
        .gap(px(space::M))
        .children(failure(desktop, ui))
        .child(page::explained(
            ui.sentence(guidance(desktop, style)),
            page::rows().child(sides.flow()),
            space::M,
        ))
}

/// The same choices for the Settings window, one card for each side.
pub(in crate::windows_app::view) fn render_sources(
    desktop: &Desktop,
    accessibility: Option<&AccessibilityFrame>,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let ui = Ui {
        style,
        frame: accessibility,
        cx,
    };
    page::stack()
        .gap(px(space::L))
        .children(failure(desktop, ui))
        .child(
            group(style, microphone_title(style), None)
                .child(card(style, microphones(desktop, ui))),
        )
        .child(
            group(style, meeting_title(style), refresh(desktop, ui))
                .child(card(style, programs(desktop, ui))),
        )
}

fn microphone_title(style: Style) -> &'static str {
    style.t("Microphone (You)", "Микрофон (Вы)")
}

fn meeting_title(style: Style) -> &'static str {
    style.t("Meeting audio (Others)", "Звук встречи (Собеседники)")
}

/// The names of both sides where nobody has to be told whose voice it is.
pub(in crate::windows_app::view) fn side_names(style: Style) -> [&'static str; 2] {
    [microphone_title(style), meeting_title(style)].map(without_speaker)
}

/// The search itself failed. It is this page's status, because nothing
/// under it can be trusted until it works again.
fn failure(desktop: &Desktop, ui: Ui<'_>) -> Option<Div> {
    let copy = search_failure(desktop, ui.style)?.label();
    let again = again("refresh-after-failure", ui);
    Some(ui.announced(Target::WindowFeedback, Tone::Danger, copy, Some(again)))
}

/// How the names of the two lists are written, so that both look alike and
/// the longer one leaves room for the control beside it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Form {
    Whole,
    /// A size smaller and without the icon.
    Small,
    /// Also without the speaker in brackets, whom a screen reader still names.
    Short,
}

impl Form {
    /// `words` is the width of the longer name in its two sizes, `room` that
    /// of its line, in points on screen.
    fn fitting(words: [f32; 2], room: f32, scale: f32) -> Self {
        // The control, its gap and what other fonts need for the same words.
        let control = 48. * scale;
        let icon = 18. * scale;
        if words[0] + icon <= room - control {
            Self::Whole
        } else if words[1] <= room - control {
            Self::Small
        } else {
            Self::Short
        }
    }
}

/// "Microphone (You)" without its second part.
fn without_speaker(title: &'static str) -> &'static str {
    title.split_once(" (").map_or(title, |(name, _)| name)
}

/// A named list of rows, with the control for the whole list at its end.
fn heading(
    title: &'static str,
    glyph: Icon,
    end: Option<Stateful<Div>>,
    ui: Ui<'_>,
) -> page::Adaptive {
    let theme = ui.style.theme;
    // Both lists have an Off, so a screen reader hears whose list it is.
    let marker = ui.says(title);
    let longest = meeting_title(ui.style);
    page::adaptive(move |room, window| {
        let page =
            f32::from(window.viewport_size().width) - 2. * (page::PANEL_INSET - page::ROW_REACH);
        let half = (page - space::L) / 2.;
        let form = if half < COLUMN * room.scale {
            // One column under the other has room for everything.
            Form::Whole
        } else {
            let mut width = |size| page::words_width(longest.into(), size, window);
            let words = [width(rems(1.)), width(text::body())];
            Form::fitting(words, half - 2. * page::ROW_REACH, room.scale)
        };
        let glyph = (form == Form::Whole)
            .then(|| icon_sized(glyph, rems(1.)).text_color(rgb(theme.palette.accent)));
        let title = match form {
            Form::Short => without_speaker(title),
            Form::Whole | Form::Small => title,
        };
        page::heading(
            div()
                .flex()
                .items_center()
                // The name stands over those of the rows.
                .gap(px(space::M + 2.))
                .min_h(rems(1.875))
                .mb(px(space::XS))
                .px(px(page::ROW_REACH))
                .children(glyph)
                .child(
                    kit::row_title(theme, title)
                        .relative()
                        .flex_1()
                        .min_w_0()
                        .when(form != Form::Whole, |title| title.text_size(text::body()))
                        .children(marker),
                )
                .children(end),
        )
    })
}

/// The quiet Refresh over the programs. A line that says what is missing or
/// what failed brings its own, with its words.
fn refresh(desktop: &Desktop, ui: Ui<'_>) -> Option<Stateful<Div>> {
    let sources = &desktop.sources;
    let theme = ui.style.theme;
    if sources.busy {
        return Some(
            div()
                .id("sources-busy-place")
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(rems(1.625))
                .child(kit::spinner(theme, "sources-busy")),
        );
    }
    let explained = sources.error.is_some()
        || sources.applications.is_empty()
        || missing_app(desktop, ui.style).is_some();
    if explained {
        return None;
    }
    let label = ui.tr("Refresh sources", "Обновить источники");
    let button = kit::icon_button("refresh-sources", Icon::Refresh)
        .size(Size::Small)
        .build(theme)
        .tooltip(kit::tooltip(theme, label));
    Some(ui.wire(button, label, Kind::Button, AudioChoice::Refresh))
}

/// Starts a new search from the line that asks for one.
fn again(id: &'static str, ui: Ui<'_>) -> Stateful<Div> {
    ui.button(
        id,
        ui.tr("Refresh", "Обновить"),
        Role::Secondary,
        Some(Icon::Refresh),
        AudioChoice::Refresh,
    )
}

/// What is missing on one side, with a new search beside it.
fn missing(id: &'static str, tone: Tone, copy: impl Into<String>, ui: Ui<'_>) -> Div {
    inset(ui.trouble(tone, copy, Some(again(id, ui))))
}

/// The first search, before there is a list to show.
fn searching(id: &'static str, ui: Ui<'_>) -> Div {
    let copy = ui.tr("Looking for sources…", "Ищем источники звука…");
    inset(ui.read(page::working_note(id, copy), copy))
}

/// The button that shows the rest of a list, or folds it again.
fn rest(
    id: &'static str,
    list: SourceChooser,
    folded: usize,
    more: &'static str,
    fewer: &'static str,
    desktop: &Desktop,
    ui: Ui<'_>,
) -> Option<Stateful<Div>> {
    let open = desktop.chooser == Some(list);
    (folded > 0).then(|| {
        let label = match open {
            true => fewer.to_owned(),
            false => format!("{more} ({folded})"),
        };
        ui.unfolds(
            id,
            label.clone(),
            label,
            open,
            Kind::Button,
            AudioChoice::Toggle(list, desktop.chooser),
        )
    })
}

/// Your side of the call: the default, Off, then every connected one.
fn microphones(desktop: &Desktop, ui: Ui<'_>) -> Div {
    let audio = &desktop.settings.preferences.audio;
    let sources = &desktop.sources;
    let devices = &sources.microphones;
    let chosen = devices.iter().position(|device| {
        audio.microphone_enabled
            && audio.microphone_device_uid.as_deref() == Some(device.id.as_str())
    });
    let more = desktop.chooser == Some(SourceChooser::Microphone);
    let first = shown_at_once(devices.len(), chosen);
    let folded = first.iter().filter(|shown| !**shown).count();
    let nothing = devices.is_empty() && !sources.unknown(true);
    let problem = missing_microphone(desktop, ui.style)
        .map(|copy| (Tone::Warning, copy))
        .or_else(|| {
            nothing.then(|| {
                let copy = ui.tr(
                    "No microphone found. Connect one, then refresh.",
                    "Микрофон не найден. Подключите его и обновите список.",
                );
                (Tone::Neutral, copy)
            })
        });
    let row = |id: SharedString, title: SharedString, selected, choice| {
        ui.option(id, title, None, None, (Mark::Radio, selected), choice)
    };
    page::stack()
        .gap(px(space::XXS))
        .children(problem.map(|(tone, copy)| missing("refresh-microphones", tone, copy, ui)))
        .when(devices.is_empty() && sources.busy, |list| {
            list.child(searching("microphones-busy", ui))
        })
        .when(!nothing, |list| {
            list.child(row(
                "mic-default".into(),
                ui.tr("Windows default", "По умолчанию в Windows").into(),
                audio.microphone_enabled && audio.microphone_device_uid.is_none(),
                AudioChoice::DefaultMicrophone,
            ))
        })
        .child(row(
            "mic-off".into(),
            ui.tr("Off", "Выкл.").into(),
            !audio.microphone_enabled,
            AudioChoice::MicrophoneOff,
        ))
        .children(
            devices
                .iter()
                .enumerate()
                .filter(|(index, _)| more || first[*index])
                .map(|(index, device)| {
                    row(
                        format!("mic-device:{}", device.id).into(),
                        device.name.clone().into(),
                        chosen == Some(index),
                        AudioChoice::Device(device.id.clone()),
                    )
                }),
        )
        .children(rest(
            "toggle-more-microphones",
            SourceChooser::Microphone,
            folded,
            ui.tr("More microphones", "Другие микрофоны"),
            ui.tr("Fewer microphones", "Меньше микрофонов"),
            desktop,
            ui,
        ))
}

/// The other side of the call: the open programs, then everything the
/// computer plays.
fn programs(desktop: &Desktop, ui: Ui<'_>) -> Div {
    let audio = &desktop.settings.preferences.audio;
    let sources = &desktop.sources;
    let apps = &sources.applications;
    let one = audio.system_audio_enabled && audio.system_scope == SystemAudioScope::Application;
    let chosen = apps
        .iter()
        .position(|app| one && audio.application_bundle_id.as_deref() == Some(app.id.as_str()));
    let more = desktop.chooser == Some(SourceChooser::Application);
    let first = shown_at_once(apps.len(), chosen);
    let folded = first.iter().filter(|shown| !**shown).count();
    let gone = missing_app(desktop, ui.style);
    let nothing = apps.is_empty() && !sources.unknown(true);
    let explained = gone.is_some() || nothing;
    let problem = gone.map(|copy| (Tone::Warning, copy)).or_else(|| {
        nothing.then(|| {
            let copy = ui.tr(
                "No meeting app is open. Open yours, then refresh.",
                "Приложение для встреч не открыто. Откройте его и обновите список.",
            );
            (Tone::Neutral, copy.to_owned())
        })
    });
    let browser = ui.tr(
        "May include sound from its other tabs",
        "Может захватить звук других вкладок",
    );
    let only_you = audio.microphone_enabled && !audio.system_audio_enabled;
    page::stack()
        .gap(px(space::XXS))
        .children(problem.map(|(tone, copy)| missing("refresh-applications", tone, copy, ui)))
        .when(apps.is_empty() && sources.busy, |list| {
            list.child(searching("applications-busy", ui))
        })
        .children(
            apps.iter()
                .enumerate()
                .filter(|(index, _)| more || first[*index])
                .map(|(index, app)| {
                    // Two programs of one name are told apart by their place.
                    let detail = sources
                        .application_path(app)
                        .map(SharedString::new)
                        .or_else(|| {
                            (app_kind(&app.id) == Some(AppKind::Browser)).then(|| browser.into())
                        });
                    ui.option(
                        SharedString::from(format!("audio-app:{}", app.id)),
                        app.name.clone(),
                        detail,
                        None,
                        (Mark::Radio, chosen == Some(index)),
                        AudioChoice::Application(app.id.clone()),
                    )
                }),
        )
        // The app for the call may simply not be running yet.
        .when(
            !apps.is_empty() && !explained && only_you && sources.call_apps().next().is_none(),
            |list| {
                list.child(inset(ui.sentence(ui.tr(
                    "Call app not here? Open it, then refresh.",
                    "Нет в списке? Откройте его и обновите.",
                ))))
            },
        )
        .children(rest(
            "toggle-more-apps",
            SourceChooser::Application,
            folded,
            ui.tr("More apps", "Другие приложения"),
            ui.tr("Fewer apps", "Меньше приложений"),
            desktop,
            ui,
        ))
        .child(
            ui.option(
                "loopback-all",
                ui.tr("All system audio", "Весь системный звук"),
                Some(
                    ui.tr(
                        "Everything this PC plays, including notifications",
                        "Любой звук компьютера, включая уведомления",
                    )
                    .into(),
                ),
                None,
                (Mark::Radio, audio.system_audio_enabled && !one),
                AudioChoice::AllComputerAudio,
            ),
        )
        .child(ui.option(
            "loopback-off",
            ui.tr("Off", "Выкл."),
            None,
            None,
            (Mark::Radio, !audio.system_audio_enabled),
            AudioChoice::ComputerAudioOff,
        ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows_app::capture::WinAudioApplication;
    use freely_storage::InterfaceLanguage::{English, Russian};

    #[test]
    fn only_the_first_entries_and_the_chosen_one_are_listed_at_once() {
        assert_eq!(shown_at_once(0, None), Vec::<bool>::new());
        // One too many is not worth a button of its own.
        assert_eq!(shown_at_once(4, None), [true; 4]);
        assert_eq!(
            shown_at_once(6, None),
            [true, true, true, false, false, false]
        );
        assert_eq!(
            shown_at_once(6, Some(1)),
            [true, true, true, false, false, false]
        );
        // The chosen one never hides, and the list stays as long.
        assert_eq!(
            shown_at_once(6, Some(4)),
            [true, true, false, false, true, false]
        );
    }

    #[test]
    fn a_narrow_column_shortens_its_name_before_it_meets_the_control() {
        // The longer Russian name in both sizes, in columns of 640 and 520.
        let words = [232., 203.];
        assert_eq!(Form::fitting(words, 300., 1.), Form::Whole);
        assert_eq!(Form::fitting(words, 268., 1.), Form::Small);
        assert_eq!(Form::fitting(words, 216., 1.), Form::Short);
        for language in [English, Russian] {
            let style = Style::for_tests(language);
            for title in [microphone_title(style), meeting_title(style)] {
                let short = without_speaker(title);
                assert!(title.starts_with(short) && !short.contains('('));
            }
        }
        assert_eq!(without_speaker("Off"), "Off");
        assert_eq!(
            side_names(Style::for_tests(English)),
            ["Microphone", "Meeting audio"]
        );
    }

    #[tokio::test]
    async fn the_page_names_what_it_hears_and_what_is_gone() {
        let root = tempfile::tempdir().unwrap();
        let mut desktop = Desktop::load(
            root.path().to_owned(),
            tokio::runtime::Handle::current(),
            Default::default(),
        )
        .unwrap();
        let (english, russian) = (Style::for_tests(English), Style::for_tests(Russian));
        let zoom = r"C:\Users\Alex\Zoom\bin\Zoom.exe";
        let audio = &mut desktop.settings.preferences.audio;
        audio.microphone_enabled = false;
        audio.system_audio_enabled = true;
        audio.system_scope = SystemAudioScope::Application;
        audio.application_bundle_id = Some(zoom.into());
        desktop.sources.applications = vec![WinAudioApplication {
            id: r"C:\Tools\aria.exe".into(),
            name: "aria".into(),
        }];
        // A closed program still has the name people know.
        assert_eq!(
            missing_app(&desktop, english).as_deref(),
            Some("Zoom isn't open")
        );
        desktop.sources.applications[0] = WinAudioApplication {
            id: zoom.into(),
            name: "Zoom".into(),
        };
        assert_eq!(missing_app(&desktop, english), None);
        assert_eq!(
            guidance(&desktop, english),
            "Freely will hear only Zoom, not you."
        );
        // An unfinished search cannot say that something is gone.
        desktop.settings.preferences.audio.microphone_enabled = true;
        desktop.sources.busy = true;
        assert_eq!(missing_microphone(&desktop, english), None);
        desktop.sources.busy = false;
        assert_eq!(
            missing_microphone(&desktop, russian),
            Some("Ни один микрофон не подключён")
        );
        // After a failed search nothing is promised, and the failure names
        // what was looked for, with its own text for a support request.
        desktop.sources.error = Some("WASAPI: HRESULT 0x88890004".into());
        let choose = "Your microphone, the app your call is in, or both.";
        assert_eq!(guidance(&desktop, english), choose);
        assert_eq!(
            search_failure(&desktop, english).unwrap().label(),
            "Freely couldn't look for microphones and apps. WASAPI: HRESULT 0x88890004"
        );
    }
}
