//! Source discovery and selection for the preparation and Settings windows.
//! Discovery errors belong to this list: a late refresh must not clear a
//! model, credential, or meeting error reported by another user action.
use super::{
    capture::{self, WinAudioApplication},
    settings_window::Section,
    speech_setup::Step as CloudStep,
    Desktop, SetupWindow, SourceChooser,
};
use freely_audio::AudioCaptureError;
use freely_desktop::onboarding::Step;
use freely_platform_win::wasapi_capture::WinAudioDevice;
use freely_storage::{AudioPreferences, DesktopLocalSpeechModel, SystemAudioScope};
use gpui::{Context, Task, Window};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::time::Duration;

/// How long Freely waits before it looks for a missing source again.
const LOOK_AGAIN: Duration = Duration::from_secs(3);

/// What an open program is to a call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AppKind {
    Meeting,
    Browser,
}

/// The programs people call with most often, then browsers for web meetings,
/// by the end of their path. The position is the order in the list, unknown
/// programs follow alphabetically. The name is the one people use.
const KNOWN_APPS: [(&[&str], &str, AppKind); 14] = [
    (&["\\zoom.exe"], "Zoom", AppKind::Meeting),
    (
        &["\\ms-teams.exe", "\\teams.exe"],
        "Microsoft Teams",
        AppKind::Meeting,
    ),
    (&["\\slack.exe"], "Slack", AppKind::Meeting),
    (
        &["\\ciscocollabhost.exe", "\\atmgr.exe"],
        "Webex",
        AppKind::Meeting,
    ),
    (&["\\discord.exe"], "Discord", AppKind::Meeting),
    (&["\\telegram.exe"], "Telegram", AppKind::Meeting),
    (&["\\chrome.exe"], "Google Chrome", AppKind::Browser),
    (&["\\msedge.exe"], "Microsoft Edge", AppKind::Browser),
    (&["\\firefox.exe"], "Firefox", AppKind::Browser),
    (
        &["\\yandexbrowser\\application\\browser.exe"],
        "Yandex Browser",
        AppKind::Browser,
    ),
    (&["\\opera.exe"], "Opera", AppKind::Browser),
    (&["\\brave.exe"], "Brave", AppKind::Browser),
    (&["\\vivaldi.exe"], "Vivaldi", AppKind::Browser),
    (&["\\arc.exe"], "Arc", AppKind::Browser),
];

/// The place of a program in the list and what it is to a call.
fn known_app(path: &str) -> Option<(usize, &'static str, AppKind)> {
    let path = path.to_ascii_lowercase();
    KNOWN_APPS
        .iter()
        .enumerate()
        .find(|(_, (ends, _, _))| ends.iter().any(|end| path.ends_with(end)))
        .map(|(place, (_, name, kind))| (place, *name, *kind))
}

pub(super) fn app_kind(path: &str) -> Option<AppKind> {
    known_app(path).map(|(_, _, kind)| kind)
}

/// Windows only knows the name of the program's file. People know the name
/// of the app, and for the rest the file name reads better without `.exe`.
fn app_name(path: &str, file: String) -> String {
    if let Some((_, name, _)) = known_app(path) {
        return name.to_owned();
    }
    let stem = file.len().saturating_sub(4);
    match file.get(stem..) {
        Some(end) if stem > 0 && end.eq_ignore_ascii_case(".exe") => file[..stem].to_owned(),
        _ => file,
    }
}

/// The order people expect in a list of names.
fn by_name(one: &str, other: &str) -> Ordering {
    one.to_lowercase().cmp(&other.to_lowercase())
}

#[derive(Default)]
pub(super) struct Sources {
    pub(super) microphones: Vec<WinAudioDevice>,
    pub(super) applications: Vec<WinAudioApplication>,
    duplicate_app_ids: HashSet<String>,
    pub(super) busy: bool,
    pub(super) error: Option<String>,
    /// The one open call app was chosen for the user already.
    call_app_suggested: bool,
    /// Looks for a chosen source that is missing until it is there.
    awaited: Option<Task<()>>,
}

async fn discover() -> Sources {
    let (microphones, applications) =
        tokio::join!(capture::list_microphones(), capture::list_applications());
    Sources::discovered(microphones, applications)
}

impl Sources {
    fn discovered(
        microphones: Result<Vec<WinAudioDevice>, AudioCaptureError>,
        applications: Result<Vec<WinAudioApplication>, AudioCaptureError>,
    ) -> Self {
        let error = microphones
            .as_ref()
            .err()
            .or_else(|| applications.as_ref().err())
            .map(ToString::to_string);
        let mut microphones = microphones.unwrap_or_default();
        // Two devices of one name keep their order between searches.
        microphones.sort_by(|one, other| {
            by_name(&one.name, &other.name).then_with(|| one.id.cmp(&other.id))
        });
        let mut applications = applications.unwrap_or_default();
        for app in &mut applications {
            app.name = app_name(&app.id, std::mem::take(&mut app.name));
        }
        let place = |app: &WinAudioApplication| known_app(&app.id).map(|(place, _, _)| place);
        applications.sort_by(|one, other| match (place(one), place(other)) {
            (Some(one), Some(other)) => one.cmp(&other),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => by_name(&one.name, &other.name),
        });
        // Only disambiguate applications with identical display names. Build
        // this index once per refresh, outside GPUI's per-frame render path.
        let mut names = HashMap::new();
        let mut duplicate_app_ids = HashSet::new();
        for app in &applications {
            if let Some(previous) = names.insert(app.name.to_ascii_lowercase(), &app.id) {
                duplicate_app_ids.insert(previous.clone());
                duplicate_app_ids.insert(app.id.clone());
            }
        }
        Self {
            microphones,
            applications,
            duplicate_app_ids,
            busy: false,
            error,
            call_app_suggested: false,
            awaited: None,
        }
    }

    /// Takes over what a search found.
    fn replace(&mut self, found: Self) {
        *self = Self {
            call_app_suggested: self.call_app_suggested,
            awaited: self.awaited.take(),
            ..found
        };
    }

    /// Where the program is, when another open one has the same name.
    pub(super) fn application_path<'a>(&self, app: &'a WinAudioApplication) -> Option<&'a str> {
        self.duplicate_app_ids
            .contains(&app.id)
            .then_some(app.id.as_str())
    }

    /// The open programs people call with. A browser may be in a call too,
    /// but Freely cannot know that.
    pub(super) fn call_apps(&self) -> impl Iterator<Item = &WinAudioApplication> {
        self.applications
            .iter()
            .filter(|app| app_kind(&app.id) == Some(AppKind::Meeting))
    }

    pub(super) fn application_name(&self, id: &str) -> Option<&str> {
        self.applications
            .iter()
            .find(|app| app.id == id)
            .map(|app| app.name.as_str())
    }

    /// The name of the chosen program, which may be closed: then its path
    /// still says what people call it.
    pub(super) fn chosen_application_name(&self, id: &str) -> String {
        self.application_name(id).map_or_else(
            || app_name(id, id.rsplit('\\').next().unwrap_or(id).to_owned()),
            str::to_owned,
        )
    }

    /// Whether an empty list only means that nobody knows yet: the search
    /// still runs, or it failed.
    pub(super) fn unknown(&self, empty: bool) -> bool {
        empty && (self.busy || self.error.is_some())
    }

    /// The chosen microphone is not connected. While the first search runs,
    /// or after it failed, nobody knows.
    pub(super) fn microphone_missing(&self, audio: &AudioPreferences) -> bool {
        audio.microphone_enabled
            && !self.unknown(self.microphones.is_empty())
            && match audio.microphone_device_uid.as_deref() {
                Some(id) => self.microphone_name(id).is_none(),
                None => self.microphones.is_empty(),
            }
    }

    /// The chosen program is not open.
    pub(super) fn application_missing(&self, audio: &AudioPreferences) -> bool {
        audio.system_audio_enabled
            && audio.system_scope == SystemAudioScope::Application
            && !self.unknown(self.applications.is_empty())
            && audio
                .application_bundle_id
                .as_deref()
                .is_some_and(|id| self.application_name(id).is_none())
    }

    /// A meeting would start without a side it was meant to hear.
    pub(super) fn lack(&self, audio: &AudioPreferences) -> bool {
        self.microphone_missing(audio) || self.application_missing(audio)
    }

    pub(super) fn microphone_name(&self, id: &str) -> Option<&str> {
        self.microphones
            .iter()
            .find(|device| device.id == id)
            .map(|device| device.name.as_str())
    }
}

impl SetupWindow {
    pub(super) fn reload_sources(&mut self, cx: &mut Context<Self>) {
        self.refresh_sources(cx, |_, _, _| {});
    }

    pub(super) fn refresh_sources(
        &mut self,
        cx: &mut Context<Self>,
        completed: impl FnOnce(&mut Self, bool, &mut Context<Self>) + 'static,
    ) {
        let Some(desktop) = self
            .desktop
            .as_mut()
            .filter(|desktop| desktop.is_idle() && !desktop.sources.busy)
        else {
            return;
        };
        desktop.sources.busy = true;
        let task = desktop.runtime.spawn(discover());
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                let Some(desktop) = this.desktop.as_mut() else {
                    return;
                };
                let refreshed = result.is_ok();
                match result {
                    Ok(sources) => desktop.sources.replace(sources),
                    Err(error) => {
                        desktop.sources.busy = false;
                        desktop.sources.error = Some(error.to_string());
                    }
                }
                this.await_missing_source(cx);
                completed(this, refreshed, cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Start waits for a chosen source that is missing, so opening the call's
    /// app or connecting the microphone has to be enough: Freely looks again
    /// by itself. The lists stay as they are until the source is there, so
    /// no row moves under the pointer.
    fn await_missing_source(&mut self, cx: &mut Context<Self>) {
        let Some(desktop) = self.desktop.as_mut() else {
            return;
        };
        let lacks = |desktop: &Desktop| desktop.sources.lack(&desktop.settings.preferences.audio);
        desktop.sources.awaited = lacks(desktop).then(|| {
            cx.spawn(async move |this, cx| loop {
                cx.background_executor().timer(LOOK_AGAIN).await;
                // Another choice ends the wait, and a meeting only pauses it.
                let search = this.update(cx, |this, _| {
                    let hidden = this.display_ui_hidden();
                    let desktop = this.desktop.as_ref().filter(|desktop| lacks(desktop))?;
                    let looks = !hidden && desktop.is_idle();
                    Some(looks.then(|| desktop.runtime.spawn(discover())))
                });
                let sources = match search {
                    Ok(Some(Some(search))) => search.await,
                    Ok(Some(None)) => continue,
                    Ok(None) | Err(_) => return,
                };
                let found = this.update(cx, |this, cx| {
                    let Some(desktop) = this.desktop.as_mut() else {
                        return true;
                    };
                    let audio = &desktop.settings.preferences.audio;
                    match sources {
                        Ok(sources) if sources.error.is_none() && !sources.lack(audio) => {
                            desktop.sources.replace(sources);
                            cx.notify();
                            true
                        }
                        _ => false,
                    }
                });
                if found.unwrap_or(true) {
                    return;
                }
            })
        });
    }

    /// A first call is worth both sides of it, so the one call app that is
    /// open is chosen until the user chooses otherwise. With several open
    /// Freely cannot know which one the call is in.
    pub(super) fn suggest_call_app(&mut self, cx: &mut Context<Self>) {
        let Some(app) = self.desktop.as_mut().and_then(suggested_call_app) else {
            return;
        };
        self.choose_system(Some(app), false, cx);
    }

    /// Opens or folds a list that starts with its first entries.
    pub(super) fn toggle_chooser(&mut self, chooser: SourceChooser, cx: &mut Context<Self>) {
        if let Some(desktop) = self.desktop.as_mut() {
            desktop.chooser = (desktop.chooser != Some(chooser)).then_some(chooser);
            cx.notify();
        }
    }

    fn choose_microphone(&mut self, enabled: bool, id: Option<String>, cx: &mut Context<Self>) {
        self.edit_settings(cx, |settings| {
            settings.preferences.audio.microphone_enabled = enabled;
            settings.preferences.audio.microphone_device_uid = id;
        });
    }

    fn choose_system(&mut self, app: Option<String>, all_audio: bool, cx: &mut Context<Self>) {
        self.edit_settings(cx, |settings| {
            let audio = &mut settings.preferences.audio;
            audio.system_audio_enabled = all_audio || app.is_some();
            audio.system_scope = if all_audio {
                SystemAudioScope::AllSystemAudio
            } else {
                SystemAudioScope::Application
            };
            audio.application_bundle_id = app;
        });
    }
}

/// The one open call app, the first time nothing else was chosen for the
/// other side of the call.
fn suggested_call_app(desktop: &mut Desktop) -> Option<String> {
    let audio = &desktop.settings.preferences.audio;
    let sources = &mut desktop.sources;
    if sources.call_app_suggested || audio.system_audio_enabled {
        return None;
    }
    let mut open = sources.call_apps();
    let (Some(app), None) = (open.next(), open.next()) else {
        return None;
    };
    let app = app.id.clone();
    drop(open);
    sources.call_app_suggested = true;
    Some(app)
}

#[derive(Clone, PartialEq, Eq)]
pub(super) enum Action {
    /// Opens or folds a list, bound to the one that was open when it was drawn.
    Toggle(SourceChooser, Option<SourceChooser>),
    MicrophoneOff,
    DefaultMicrophone,
    Device(String),
    ComputerAudioOff,
    AllComputerAudio,
    Application(String),
    Refresh,
    /// Opens the cloud speech service, or the list of all of them.
    SpeechSettings,
    /// Asks whether to leave the saved service for this PC.
    LocalSpeech,
    Parakeet,
    WhisperVariant(String),
    /// The answers to the question whether another model may stop the
    /// download that is running.
    SwitchModel(DesktopLocalSpeechModel),
    KeepDownload,
    /// Goes back from Review to the step that settles a row.
    Review(Step),
    /// Opens the meeting's notes from there.
    ReviewNotes,
    /// A control of the cloud speech editor.
    Cloud(CloudStep),
}

impl fmt::Debug for Action {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Device identifiers and selected executable paths are private.
        f.write_str("AudioChoice")
    }
}

impl Action {
    pub(super) fn available_on(&self, step: Step) -> bool {
        match self {
            Self::SpeechSettings
            | Self::LocalSpeech
            | Self::Parakeet
            | Self::WhisperVariant(_)
            | Self::SwitchModel(_)
            | Self::KeepDownload
            | Self::Toggle(SourceChooser::Models, _) => step == Step::Speech,
            Self::Review(_) | Self::ReviewNotes => step == Step::Ready,
            Self::Cloud(_) => true,
            _ => step == Step::Audio,
        }
    }

    pub(super) fn invoke(
        &self,
        view: &mut SetupWindow,
        window: &mut Window,
        cx: &mut Context<SetupWindow>,
    ) {
        if let Self::Cloud(step) = self {
            return view.cloud_speech_step(step, window, cx);
        }
        if !view.settings_accepts_control(window)
            || !view.settings_chrome_visible()
            || view.display_ui_hidden()
            || view
                .display_share
                .as_ref()
                .is_some_and(|owner| owner.confirming)
            || view.actions.is_some()
            || view.speech_consent.is_some()
            || view.pending_plan_start.is_some()
            || view
                .settings_for_window(window)
                .is_some_and(|settings| settings.section != Section::Audio)
        {
            return;
        }
        let Some(desktop) = view.desktop.as_ref().filter(|desktop| {
            desktop.is_idle()
                && desktop
                    .guide()
                    .is_none_or(|guide| self.available_on(guide.step))
        }) else {
            return;
        };
        match self {
            // On the guide's page of models the list is open already, and this
            // shows every variant.
            Self::Toggle(SourceChooser::Models, _)
                if view.local_model_options_open && view.active_guide().is_some() =>
            {
                view.toggle_chooser(SourceChooser::Models, cx)
            }
            Self::Toggle(SourceChooser::Models, _) => view.toggle_local_model_options(cx),
            Self::Toggle(chooser, drawn) if desktop.chooser == *drawn => {
                view.toggle_chooser(*chooser, cx)
            }
            Self::Toggle(..) => {}
            Self::MicrophoneOff => view.choose_microphone(false, None, cx),
            Self::DefaultMicrophone => view.choose_microphone(true, None, cx),
            Self::Device(id) if desktop.sources.microphone_name(id).is_some() => {
                view.choose_microphone(true, Some(id.clone()), cx)
            }
            Self::ComputerAudioOff => view.choose_system(None, false, cx),
            Self::AllComputerAudio => view.choose_system(None, true, cx),
            Self::Application(id) if desktop.sources.application_name(id).is_some() => {
                view.choose_system(Some(id.clone()), false, cx)
            }
            Self::Device(_) | Self::Application(_) => {}
            Self::Refresh => view.reload_sources(cx),
            Self::SpeechSettings => view.open_speech_setup(cx),
            Self::LocalSpeech if desktop.settings.cloud_speech.is_some() => {
                view.ask_for_local_speech(cx)
            }
            Self::LocalSpeech => {}
            Self::Parakeet => view.choose_local_model(DesktopLocalSpeechModel::Parakeet, cx),
            // choose_local_model revalidates the bundled manifest before saving.
            Self::WhisperVariant(model_id) => view.choose_local_model(
                DesktopLocalSpeechModel::Whisper {
                    model_id: model_id.clone(),
                },
                cx,
            ),
            Self::SwitchModel(model) if desktop.local_model.waiting.as_ref() == Some(model) => {
                view.switch_model(cx)
            }
            Self::SwitchModel(_) => {}
            Self::KeepDownload => view.keep_download(cx),
            Self::Review(step) => view.review_step(*step, cx),
            Self::ReviewNotes => view.review_notes(cx),
            Self::Cloud(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(id: &str, name: &str) -> WinAudioApplication {
        WinAudioApplication {
            id: id.into(),
            name: name.into(),
        }
    }

    fn discovered(applications: Vec<WinAudioApplication>) -> Sources {
        Sources::discovered(Err(AudioCaptureError::NoDevice), Ok(applications))
    }

    #[test]
    fn setup_limits_audio_choices_to_the_page_that_painted_them() {
        let steps = [
            Step::Welcome,
            Step::Audio,
            Step::Speech,
            Step::Answers,
            Step::Ready,
        ];
        let only_on = |action: Action, page: Step| {
            for step in steps {
                assert_eq!(action.available_on(step), step == page);
            }
        };
        only_on(
            Action::WhisperVariant("whisper-small-q5_1".into()),
            Step::Speech,
        );
        only_on(Action::SpeechSettings, Step::Speech);
        only_on(Action::LocalSpeech, Step::Speech);
        only_on(
            Action::SwitchModel(DesktopLocalSpeechModel::Parakeet),
            Step::Speech,
        );
        only_on(Action::KeepDownload, Step::Speech);
        only_on(Action::Toggle(SourceChooser::Models, None), Step::Speech);
        only_on(Action::DefaultMicrophone, Step::Audio);
        only_on(
            Action::Toggle(SourceChooser::Application, None),
            Step::Audio,
        );
        only_on(Action::Review(Step::Audio), Step::Ready);
        only_on(Action::ReviewNotes, Step::Ready);
    }

    #[test]
    fn one_failed_discovery_keeps_the_other_list_and_tells_two_apps_of_one_name_apart() {
        let sources = discovered(vec![
            app("one", "Call"),
            app("two", "News"),
            app("three", "CALL"),
            app("four", "Call"),
        ]);
        assert!(sources.microphones.is_empty());
        assert_eq!(sources.application_name("three"), Some("CALL"));
        assert_eq!(sources.error, Some(AudioCaptureError::NoDevice.to_string()));
        let paths = sources
            .applications
            .iter()
            .map(|app| sources.application_path(app))
            .collect::<Vec<_>>();
        assert_eq!(paths, [Some("one"), Some("three"), Some("four"), None]);
    }

    #[test]
    fn microphones_are_listed_by_name_whatever_its_case() {
        let device = |id: &str, name: &str| WinAudioDevice {
            id: id.into(),
            name: name.into(),
        };
        let found = vec![
            device("4", "usb mic"),
            device("2", "Webcam"),
            device("3", "Array"),
            device("1", "USB mic"),
        ];
        let sources = Sources::discovered(Ok(found), Ok(Vec::new()));
        let ids = sources.microphones.iter().map(|device| device.id.as_str());
        assert_eq!(ids.collect::<Vec<_>>(), ["3", "1", "4", "2"]);
    }

    #[test]
    fn call_apps_come_first_and_every_app_has_the_name_people_know() {
        let sources = discovered(vec![
            app(r"C:\Tools\Zebra.exe", "Zebra.exe"),
            app(
                r"C:\Program Files\Google\Chrome\Application\chrome.exe",
                "chrome.exe",
            ),
            app(r"C:\Tools\.exe", ".exe"),
            app(r"C:\Users\Alex\Zoom\bin\Zoom.exe", "Zoom.exe"),
            app(r"C:\Tools\aria.EXE", "aria.EXE"),
        ]);
        let names = |sources: &Sources| {
            let names = sources.applications.iter().map(|app| app.name.clone());
            names.collect::<Vec<_>>()
        };
        assert_eq!(
            names(&sources),
            ["Zoom", "Google Chrome", ".exe", "aria", "Zebra"]
        );
        assert_eq!(app_kind(r"C:\Zoom\Zoom.exe"), Some(AppKind::Meeting));
        assert_eq!(app_kind(r"C:\Edge\msedge.exe"), Some(AppKind::Browser));
        // Another program may end with the same letters.
        assert_eq!(app_kind(r"C:\Tools\notzoom.exe"), None);
        let mut calls = sources.call_apps().map(|app| app.name.as_str());
        assert_eq!((calls.next(), calls.next()), (Some("Zoom"), None));
    }

    #[tokio::test]
    async fn the_one_open_call_app_is_chosen_once_and_never_over_a_choice() {
        let root = tempfile::tempdir().unwrap();
        let mut desktop = Desktop::load(
            root.path().to_owned(),
            tokio::runtime::Handle::current(),
            Default::default(),
        )
        .unwrap();
        let zoom = || app(r"C:\Zoom\Zoom.exe", "Zoom.exe");
        let slack = || app(r"C:\Slack\slack.exe", "slack.exe");
        desktop.settings.preferences.audio.system_audio_enabled = false;
        // A browser may be in a call, but Freely cannot know that.
        desktop.sources = discovered(vec![app(r"C:\Edge\msedge.exe", "msedge.exe")]);
        assert_eq!(suggested_call_app(&mut desktop), None);
        desktop.sources = discovered(vec![zoom(), slack()]);
        assert_eq!(suggested_call_app(&mut desktop), None);
        desktop.sources = discovered(vec![zoom()]);
        desktop.settings.preferences.audio.system_audio_enabled = true;
        assert_eq!(suggested_call_app(&mut desktop), None);
        desktop.settings.preferences.audio.system_audio_enabled = false;
        assert_eq!(
            suggested_call_app(&mut desktop).as_deref(),
            Some(r"C:\Zoom\Zoom.exe")
        );
        assert_eq!(suggested_call_app(&mut desktop), None);
    }

    #[test]
    fn a_chosen_source_is_missing_only_once_freely_has_looked_for_it() {
        let zoom = r"C:\Zoom\Zoom.exe";
        let audio = AudioPreferences {
            microphone_enabled: false,
            system_audio_enabled: true,
            system_scope: SystemAudioScope::Application,
            application_bundle_id: Some(zoom.into()),
            ..AudioPreferences::default()
        };
        let here = discovered(vec![app(zoom, "Zoom.exe")]);
        assert!(!here.lack(&audio));
        assert!(discovered(vec![app("news", "News")]).lack(&audio));
        // An empty list after a failed or a running search says nothing.
        assert!(!discovered(Vec::new()).lack(&audio));
        let mut searching = Sources {
            busy: true,
            ..Sources::default()
        };
        assert!(!searching.lack(&audio));
        searching.busy = false;
        assert!(searching.lack(&audio));
        // The default microphone is missing when there is none at all.
        let microphone = AudioPreferences {
            microphone_enabled: true,
            system_audio_enabled: false,
            ..audio
        };
        assert!(Sources::default().lack(&microphone));
    }

    #[test]
    fn device_and_program_identifiers_stay_out_of_diagnostics() {
        let device = Action::Device("private-id".into());
        let application = Action::Application("private-app".into());
        assert!(!format!("{device:?} {application:?}").contains("private"));
    }
}
