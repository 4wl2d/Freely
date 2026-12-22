use super::*;
use crate::windows_app::settings_window::Section;
use std::sync::atomic::AtomicBool;

#[test]
fn display_privacy_confirmation_requires_the_current_window_and_prompt() {
    let privacy = |window, generation| {
        Scope::Setup(Box::new(setup::Scope::display_privacy_fixture(
            gpui::WindowId::from(window),
            generation,
        )))
    };
    let first = privacy(0x100000001u64, 1);
    let renewed = privacy(0x100000001u64, 2);
    let other_window = privacy(0x200000001u64, 1);
    let mut published = Published::default();
    let target = Target::BeginDisplayPrivacy;
    published.update(
        Some(first.clone()),
        one_sample(target, "Hide Freely", Rect::new(2., 4., 36., 48.)),
    );
    let id = target.id(published.generation);
    assert_eq!(
        published.invoke(id, &first),
        Some(Invocation::Setup(target))
    );
    assert_eq!(published.invoke(id, &renewed), None);
    assert_eq!(published.invoke(id, &other_window), None);
}

#[test]
fn image_probe_invocation_expires_after_provider_change_or_new_editor_revision() {
    use freely_storage::{ApiAnswerProvider, ApiAnswerSettings};
    let selected = ApiAnswerSettings::new(ApiAnswerProvider::Xai, "fixture".into());
    let mut other = selected.clone();
    other.provider = ApiAnswerProvider::OpenAi;
    let editor =
        |saved, revision| Scope::Setup(Box::new(setup::Scope::answers_fixture(saved, revision)));
    let first = editor(selected.clone(), 1);
    let mut published = Published::default();
    let target = Target::TestImage;
    published.update(
        Some(first.clone()),
        one_sample(target, "Test image input", Rect::new(2., 4., 36., 48.)),
    );
    let id = target.id(published.generation);
    assert_eq!(
        published.invoke(id, &first),
        Some(Invocation::Setup(target))
    );
    assert_eq!(published.invoke(id, &editor(other, 1)), None);
    assert_eq!(published.invoke(id, &editor(selected, 2)), None);
}

#[test]
fn settings_navigation_is_bound_to_the_window_and_current_section() {
    let settings = |fid, section, can_navigate| {
        Scope::Setup(Box::new(setup::Scope::settings_fixture(
            gpui::WindowId::from(fid),
            section,
            can_navigate,
            None,
        )))
    };
    let first = settings(0x100000001u64, Section::Audio, true);
    let reopen = settings(0x200000001u64, Section::Audio, true);
    let changed = settings(0x100000001u64, Section::Answers, true);
    let editing = settings(0x100000001u64, Section::Audio, false);
    let target = Target::SettingsAnswers;
    let mut published = Published::default();
    published.update(
        Some(first.clone()),
        one_sample(target, "Answer models", Rect::new(2., 4., 36., 48.)),
    );
    let id = target.id(published.generation);
    assert_eq!(
        published.invoke(id, &first),
        Some(Invocation::Setup(target))
    );
    assert_eq!(published.invoke(id, &reopen), None);
    assert_eq!(published.invoke(id, &changed), None);
    assert_eq!(published.invoke(id, &editing), None);
}

#[test]
fn page_actions_are_offered_only_on_their_own_page() {
    let window = gpui::WindowId::from(0x100000001u64);
    let settings = |section, can_navigate| {
        Scope::Setup(Box::new(setup::Scope::settings_fixture(
            window,
            section,
            can_navigate,
            None,
        )))
    };
    let mut published = Published::default();
    for (target, page) in [
        (Target::CheckUpdates, Section::About),
        (Target::OpenReleasePage, Section::About),
        (Target::OpenMeetingContext, Section::Context),
        (Target::ProfilesOpen, Section::Context),
    ] {
        for section in Section::NAVIGATION {
            let current = settings(section, true);
            published.update(
                Some(current.clone()),
                one_sample(target, "Page action", Rect::new(2., 4., 36., 48.)),
            );
            let id = target.id(published.generation);
            let expected = (section == page).then_some(Invocation::Setup(target));
            assert_eq!(published.invoke(id, &current), expected, "{section:?}");
            assert_eq!(published.invoke(id, &settings(section, false)), None);
        }
    }
}

#[test]
fn about_page_is_reachable_from_every_section_and_offers_only_navigation() {
    let window = gpui::WindowId::from(0x100000001u64);
    let settings = |section, can_navigate| {
        Scope::Setup(Box::new(setup::Scope::settings_fixture(
            window,
            section,
            can_navigate,
            None,
        )))
    };
    assert_eq!(Target::from(Section::About), Target::SettingsAbout);
    assert_eq!(
        Target::SettingsAbout.settings_section(),
        Some(Section::About)
    );
    let mut published = Published::default();
    for section in Section::NAVIGATION {
        let current = settings(section, true);
        published.update(
            Some(current.clone()),
            one_sample(
                Target::SettingsAbout,
                "About and updates",
                Rect::new(2., 4., 36., 48.),
            ),
        );
        let id = Target::SettingsAbout.id(published.generation);
        assert_eq!(
            published.invoke(id, &current),
            Some(Invocation::Setup(Target::SettingsAbout))
        );
        assert_eq!(published.invoke(id, &settings(section, false)), None);
    }
    let about = settings(Section::About, true);
    for target in [
        Target::SaveDiagnosticReport,
        Target::OpenShortcuts,
        Target::ProfilesOpen,
        Target::ConnectAnswers,
    ] {
        published.update(
            Some(about.clone()),
            one_sample(target, "Preference", Rect::new(2., 4., 36., 48.)),
        );
        assert_eq!(
            published.invoke(target.id(published.generation), &about),
            None
        );
    }
}

#[test]
fn profile_actions_require_the_same_window_and_draft() {
    use crate::windows_app::accessibility::ContextEdit;
    use crate::windows_app::context_settings::Step;
    let settings = |window, revision| {
        Scope::Setup(Box::new(
            setup::Scope::settings_fixture(
                gpui::WindowId::from(window),
                Section::Context,
                false,
                None,
            )
            .with_profile_revision(revision),
        ))
    };
    let revision = uuid::Uuid::new_v4();
    let current = settings(0x100000001_u64, revision);
    let mut published = Published::default();
    let confirm = Choice::Context(ContextEdit {
        step: Step::Profile(revision, freely_desktop::profiles::Action::Confirm),
        question: false,
    });
    published.update(Some(current.clone()), empty_samples());
    published.update_choices(vec![marked_choice(
        confirm.clone(),
        "Remove from draft",
        State::default(),
    )]);
    let id = node_id(published.generation, NODE_COUNT);
    assert_eq!(
        published.invoke(id, &current),
        Some(Invocation::Choice(confirm))
    );
    assert_eq!(
        published.invoke(id, &settings(0x100000001_u64, uuid::Uuid::new_v4())),
        None
    );
    assert_eq!(
        published.invoke(id, &settings(0x200000001_u64, revision)),
        None
    );
}

#[test]
fn shortcut_and_opacity_actions_belong_to_the_visible_interface() {
    let window = gpui::WindowId::from(0x100000001u64);
    let settings = |section, can_navigate| {
        Scope::Setup(Box::new(setup::Scope::settings_fixture(
            window,
            section,
            can_navigate,
            None,
        )))
    };
    let interface = settings(Section::Interface, true);
    let samples = |target| one_sample(target, "Preference", Rect::new(10., 15., 70., 35.));
    let mut published = Published::default();
    for target in [Target::OpenShortcuts, Target::PositionLock]
        .into_iter()
        .chain(Target::OPACITY_TARGETS)
    {
        published.update(Some(interface.clone()), samples(target));
        let id = target.id(published.generation);
        assert_eq!(
            published.invoke(id, &interface),
            Some(Invocation::Setup(target))
        );
        assert_eq!(published.invoke(id, &settings(Section::Audio, true)), None);
        assert_eq!(
            published.invoke(id, &settings(Section::Interface, false)),
            None
        );
    }
    for (index, chord) in crate::windows_app::hotkey::choices().enumerate() {
        let choice = Target::shortcut_target(index).unwrap();
        assert_eq!(
            crate::windows_app::hotkey::choices().nth(choice.shortcut_index().unwrap()),
            Some(chord)
        );
        published.update(Some(interface.clone()), samples(choice));
        assert_eq!(
            published.invoke(choice.id(published.generation), &interface),
            None
        );
    }
}

#[test]
fn actions_palette_hides_underlying_text_and_retires_button_ids() {
    let scope = Scope::Setup(Box::new(setup::Scope::fixture(None, true)));
    let mut published = Published::default();
    let samples = || one_sample(Target::StartMeeting, "Start", Rect::new(0., 0., 80., 30.));
    published.update(Some(scope.clone()), samples());
    let start = Target::StartMeeting.id(published.generation);
    assert_eq!(
        published.invoke(start, &scope),
        Some(Invocation::Setup(Target::StartMeeting))
    );
    let mut overlay = samples();
    overlay[Target::ActionsStatus as usize] = Some(Sample {
        label: "Matching actions".into(),
        value: None,
        bounds: Rect::new(0., 0., 90., 45.),
        state: State::default(),
    });
    published.update(Some(Scope::Actions), overlay);
    let tree = published.tree();
    assert_eq!(tree.nodes.len(), 2);
    assert_eq!(tree.nodes[0].1.live(), Some(Live::Polite));
    assert_eq!(published.invoke(start, &Scope::Actions), None);
    let close = Sample {
        label: "Close Actions".into(),
        value: None,
        bounds: Rect::new(60., 0., 90., 20.),
        state: State::default(),
    };
    published.update_choices(vec![(Some(Choice::CloseActions), close)]);
    let close = published
        .tree()
        .nodes
        .iter()
        .find(|(_, node)| node.label() == Some("Close Actions"))
        .unwrap()
        .0;
    assert_eq!(
        published.invoke(close, &Scope::Actions),
        Some(Invocation::Choice(Choice::CloseActions))
    );
    assert_eq!(published.invoke(close, &scope), None);
    published.update(Some(scope.clone()), samples());
    assert_eq!(published.invoke(start, &scope), None);
}

#[test]
fn settings_answer_language_is_bound_to_the_window_section_and_saved_value() {
    let window = gpui::WindowId::from(0x100000001u64);
    let settings = |window, section, can_navigate, language: &str| {
        let mut saved = freely_storage::DesktopSettings::default();
        saved.preferences.ai.answer_language = language.into();
        Scope::Setup(Box::new(
            setup::Scope::settings_fixture(window, section, can_navigate, None)
                .with_saved_settings(saved),
        ))
    };
    let answers = settings(window, Section::Answers, true, "English");
    let target = Target::NextAnswerLanguageRussian;
    let samples = || {
        one_sample(
            target,
            "Answer in Russian next meeting",
            Rect::new(1., 2., 180., 24.),
        )
    };
    let mut published = Published::default();
    published.update(Some(answers.clone()), samples());
    let id = target.id(published.generation);
    assert_eq!(
        published.invoke(id, &answers),
        Some(Invocation::AnswerLanguage {
            owner: AnswerLanguageOwner::Settings(window),
            expected: "English".into(),
            selected: "Russian",
        }),
    );

    let updated = settings(window, Section::Answers, true, "Russian");
    for stale in [
        settings(
            gpui::WindowId::from(0x200000001u64),
            Section::Answers,
            true,
            "English",
        ),
        settings(window, Section::Audio, true, "English"),
        settings(window, Section::Answers, false, "English"),
        updated.clone(),
    ] {
        assert_eq!(published.invoke(id, &stale), None);
    }
    published.update(Some(updated.clone()), samples());
    assert_eq!(published.invoke(id, &updated), None);
}

#[cfg(feature = "whisper-local")]
#[test]
fn recommended_models_can_be_invoked_only_from_local_preparation() {
    use freely_storage::{CloudSpeechSettings, DesktopSettings, YandexSpeechKitRegion};

    let preparation = Scope::Setup(Box::new(setup::Scope::fixture(None, false)));
    let mut saved_settings = DesktopSettings::default();
    saved_settings.cloud_speech = Some(CloudSpeechSettings::new_yandex(
        YandexSpeechKitRegion::Kazakhstan,
        "ru-RU".into(),
        "general:rc".into(),
    ));
    let cloud = Scope::Setup(Box::new(
        setup::Scope::fixture(None, false).with_saved_settings(saved_settings),
    ));
    let settings = Scope::Setup(Box::new(setup::Scope::settings_fixture(
        gpui::WindowId::from(0x100000001u64),
        Section::Audio,
        true,
        None,
    )));
    for target in [
        Target::ChooseLocalParakeet,
        Target::ChooseLocalWhisperFast,
        Target::ChooseLocalWhisperQuality,
    ] {
        let samples = || one_sample(target, "Model choice", Rect::new(1., 2., 80., 24.));
        let mut published = Published::default();
        assert!(published.update(Some(preparation.clone()), samples()));
        let id = target.id(published.generation);
        assert_eq!(
            published.invoke(id, &preparation),
            Some(Invocation::Setup(target))
        );
        assert_eq!(published.invoke(id, &settings), None);
        assert_eq!(published.invoke(id, &cloud), None);
        assert!(published.update(Some(cloud.clone()), samples()));
        assert_eq!(
            published.invoke(target.id(published.generation), &cloud),
            None
        );
    }
}

#[cfg(feature = "whisper-local")]
#[test]
fn whisper_speech_language_invoke_is_bound_to_the_current_local_audio_settings() {
    use freely_storage::{DesktopLocalSpeechModel, DesktopSettings};

    let mut whisper = DesktopSettings::default();
    whisper.local_speech = DesktopLocalSpeechModel::Whisper {
        model_id: "whisper-base-q5_1".into(),
    };
    let settings = |window, section, can_navigate, saved: &DesktopSettings| {
        Scope::Setup(Box::new(
            setup::Scope::settings_fixture(
                gpui::WindowId::from(window),
                section,
                can_navigate,
                None,
            )
            .with_saved_settings(saved.clone()),
        ))
    };
    let window = 0x100000001u64;
    let audio = settings(window, Section::Audio, true, &whisper);
    let target = Target::WhisperLanguageRussian;
    let samples = || one_sample(target, "Russian", Rect::new(1., 2., 80., 24.));
    let mut published = Published::default();
    published.update(Some(audio.clone()), samples());
    let id = target.id(published.generation);
    assert_eq!(
        published.invoke(id, &audio),
        Some(Invocation::Setup(target))
    );
    assert_eq!(target.whisper_language(), Some("ru"));

    let mut changed = whisper.clone();
    changed.preferences.audio.speech_language = "auto".into();
    for stale in [
        settings(window, Section::Audio, false, &whisper),
        settings(window, Section::Interface, true, &whisper),
        settings(0x200000001u64, Section::Audio, true, &whisper),
        settings(window, Section::Audio, true, &DesktopSettings::default()),
        settings(window, Section::Audio, true, &changed),
    ] {
        assert_eq!(published.invoke(id, &stale), None);
    }

    let parakeet = settings(window, Section::Audio, true, &DesktopSettings::default());
    published.update(Some(parakeet.clone()), samples());
    assert_eq!(
        published.invoke(target.id(published.generation), &parakeet),
        None
    );
}

#[test]
fn settings_diagnostics_retires_save_invocation_when_the_report_starts() {
    let window = gpui::WindowId::from(0x100000001u64);
    let settings = |window, section, can_navigate| {
        Scope::Setup(Box::new(setup::Scope::settings_fixture(
            window,
            section,
            can_navigate,
            None,
        )))
    };
    let diagnostics = settings(window, Section::Diagnostics, true);
    let saving = Scope::Setup(Box::new(setup::Scope::saving_diagnostic_report(
        freely_storage::DesktopSettings::default(),
        window,
    )));
    let save = Target::SaveDiagnosticReport;
    let status = Target::DiagnosticReportStatus;
    let bounds = Rect::new(1., 2., 280., 48.);
    let label = "Save diagnostics…";
    let samples = || one_sample(save, label, bounds);
    let mut published = Published::default();
    published.update(Some(diagnostics.clone()), samples());
    let id = save.id(published.generation);
    let tree = published.tree();
    let button = &tree.nodes.iter().find(|(node, _)| *node == id).unwrap().1;
    assert_eq!(button.role(), Role::Button);
    assert_eq!(button.label(), Some(label));
    assert!(button.supports_action(Action::Click));
    assert_eq!(
        published.invoke(id, &diagnostics),
        Some(Invocation::Setup(save))
    );

    for blocked in [
        settings(window, Section::Audio, true),
        settings(window, Section::Diagnostics, false),
        settings(
            gpui::WindowId::from(0x200000001u64),
            Section::Diagnostics,
            true,
        ),
        saving.clone(),
    ] {
        assert_eq!(published.invoke(id, &blocked), None);
    }

    // Even if a marker survived the transition, the saving scope never invokes it.
    let mut busy_samples = samples();
    let message = "Saving report…";
    busy_samples[status as usize] = Some(Sample {
        bounds,
        label: message.to_owned(),
        value: None,
        state: State::default(),
    });
    published.update(Some(saving.clone()), busy_samples);
    let tree = published.tree();
    let reading = |target: Target| {
        let id = target.id(published.generation);
        &tree.nodes.iter().find(|(node, _)| *node == id).unwrap().1
    };
    assert!(!reading(save).supports_action(Action::Click));
    assert_eq!(reading(status).role(), Role::Status);
    assert_eq!(reading(status).label(), Some(message));
    assert!(!reading(status).supports_action(Action::Click));
    assert_eq!(
        published.invoke(save.id(published.generation), &saving),
        None
    );

    published.update(Some(diagnostics.clone()), samples());
    assert_eq!(published.invoke(id, &diagnostics), None);
}

#[test]
fn settings_audio_cancel_is_bound_to_the_exact_download() {
    let settings = |download| {
        Scope::Setup(Box::new(setup::Scope::settings_fixture(
            gpui::WindowId::from(0x100000001u64),
            Section::Audio,
            true,
            Some(download),
        )))
    };
    let first = settings(Arc::new(AtomicBool::new(false)));
    let replacement = settings(Arc::new(AtomicBool::new(false)));
    let mut published = Published::default();
    let target = Target::CancelModel;
    published.update(
        Some(first.clone()),
        one_sample(target, "Cancel download", Rect::new(2., 4., 36., 48.)),
    );
    let id = target.id(published.generation);
    assert_eq!(
        published.invoke(id, &first),
        Some(Invocation::Setup(target))
    );
    assert_eq!(published.invoke(id, &replacement), None);
}

#[test]
fn speech_consent_invoke_expires_when_the_prompt_reopens_or_the_route_changes() {
    let id = Uuid::from_u128(1);
    let visible = Scope::Setup(Box::new(setup::Scope::speech_consent_fixture(id, true)));
    let reopened = Scope::Setup(Box::new(setup::Scope::speech_consent_fixture(
        Uuid::from_u128(2),
        true,
    )));
    let changed = Scope::Setup(Box::new(setup::Scope::speech_consent_fixture(id, false)));
    let mut published = Published::default();
    let confirm = Target::ConfirmSpeechConsent;
    published.update(
        Some(visible.clone()),
        one_sample(
            confirm,
            "Agree and start meeting",
            Rect::new(2., 4., 36., 48.),
        ),
    );
    let first = confirm.id(published.generation);
    assert_eq!(
        published.invoke(first, &visible),
        Some(Invocation::Setup(confirm))
    );
    assert_eq!(published.invoke(first, &reopened), None);
    assert_eq!(published.invoke(first, &changed), None);
}

#[test]
fn welcome_disclosure_supplies_full_read_only_uia_text() {
    let scope = Scope::Setup(Box::new(setup::Scope::welcome_fixture(
        freely_storage::InterfaceLanguage::English,
    )));
    let target = Target::WelcomeIntro;
    let text = "Welcome to Freely. Local audio stays on this PC. Cloud audio needs approval.";
    let mut published = Published::default();
    published.update(
        Some(scope.clone()),
        one_sample(target, text, Rect::new(2., 4., 280., 110.)),
    );
    let id = target.id(published.generation);
    let tree = published.tree();
    let node = &tree.nodes.iter().find(|(node, _)| *node == id).unwrap().1;
    assert_eq!(node.role(), Role::Label);
    assert_eq!(node.value(), Some(text));
    assert!(!node.supports_action(Action::Click));
    assert_eq!(published.invoke(id, &scope), None);
}

#[test]
fn a_welcome_action_expires_after_a_language_or_page_change() {
    use freely_storage::InterfaceLanguage;

    let english = Scope::Setup(Box::new(setup::Scope::welcome_fixture(
        InterfaceLanguage::English,
    )));
    let russian = Scope::Setup(Box::new(setup::Scope::welcome_fixture(
        InterfaceLanguage::Russian,
    )));
    let preparation = Scope::Setup(Box::new(setup::Scope::fixture(None, true)));
    let bounds = Rect::new(2., 4., 36., 48.);
    for (target, label) in [
        (Target::WelcomeStart, "Set up audio"),
        (Target::WelcomeLanguage, "Русский"),
    ] {
        let mut published = Published::default();
        published.update(Some(english.clone()), one_sample(target, label, bounds));
        let id = target.id(published.generation);
        let tree = published.tree();
        let node = &tree.nodes.iter().find(|(node, _)| *node == id).unwrap().1;
        assert_eq!(node.label(), Some(label));
        assert!(node.supports_action(Action::Click));
        assert_eq!(
            published.invoke(id, &english),
            Some(Invocation::Setup(target))
        );
        assert_eq!(published.invoke(id, &russian), None);
        assert_eq!(published.invoke(id, &preparation), None);
    }
}

#[test]
fn guide_only_invokes_painted_controls_for_the_current_step_and_readiness() {
    use freely_desktop::onboarding::Step;
    use freely_desktop::windows_onboarding::{Audio, Guide};
    let page = |step, ready| {
        Scope::Setup(Box::new(setup::Scope::guide_fixture(Guide::new(
            step,
            Audio::Selected,
            ready,
            false,
        ))))
    };
    let speech = page(Step::Speech, true);
    let unverified = page(Step::Speech, false);
    let answers = page(Step::Answers, true);
    let ready = page(Step::Ready, true);
    let target = Target::GuideConfirmSpeech;
    let mut published = Published::default();
    published.update(
        Some(speech.clone()),
        one_sample(target, "Continue", Rect::new(2., 4., 150., 38.)),
    );
    let id = target.id(published.generation);
    assert_eq!(
        published.invoke(id, &speech),
        Some(Invocation::Setup(target))
    );
    assert_eq!(published.invoke(id, &unverified), None);
    assert_eq!(published.invoke(id, &answers), None);
    assert_eq!(answers.invocation(Target::GuideUseAnswers), None);
    assert_eq!(answers.invocation(Target::StartMeeting), None);
    assert_eq!(
        ready.invocation(Target::StartMeeting),
        Some(Invocation::Setup(Target::StartMeeting))
    );
    assert_eq!(ready.invocation(Target::ConnectAnswers), None);
    assert_eq!(speech.invocation(Target::WhisperLanguageAuto), None);
    let mut whisper = freely_storage::DesktopSettings::default();
    whisper.local_speech = freely_storage::DesktopLocalSpeechModel::Whisper {
        model_id: "whisper-base-q5_1".to_owned(),
    };
    let page = |step| {
        let guide = Guide::new(step, Audio::Selected, true, false);
        Scope::Setup(Box::new(
            setup::Scope::guide_fixture(guide).with_saved_settings(whisper.clone()),
        ))
    };
    let language = Target::WhisperLanguageAuto;
    assert_eq!(
        page(Step::Speech).invocation(language),
        cfg!(feature = "whisper-local").then_some(Invocation::Setup(language))
    );
    assert_eq!(page(Step::Answers).invocation(language), None);
}

#[test]
fn changing_answer_mode_retires_start_and_the_previous_toggle() {
    let ready =
        setup::Scope::fixture(None, true).with_part(crate::windows_app::preparation::Part::Answers);
    let enabled = Scope::Setup(Box::new(ready.clone().with_answer_mode(false)));
    let transcription = Scope::Setup(Box::new(ready.clone().with_answer_mode(true)));
    let disconnected = Scope::Setup(Box::new(ready));
    let mut published = Published::default();
    let samples = |toggle| {
        let mut rows = one_sample(toggle, "Change mode", Rect::new(1., 2., 80., 24.));
        rows[Target::StartMeeting as usize] = Some(Sample {
            bounds: Rect::new(1., 28., 80., 48.),
            label: "Start meeting".into(),
            value: None,
            state: State::default(),
        });
        rows
    };
    let toggle = Target::UseTranscriptionOnly;
    published.update(Some(enabled.clone()), samples(toggle));
    let old_toggle = toggle.id(published.generation);
    let old_start = Target::StartMeeting.id(published.generation);
    assert_eq!(
        published.invoke(old_toggle, &enabled),
        Some(Invocation::Setup(toggle))
    );
    assert_eq!(published.invoke(old_toggle, &disconnected), None);
    assert_eq!(published.invoke(old_toggle, &transcription), None);
    assert_eq!(published.invoke(old_start, &transcription), None);
    // On the page itself each way of answering is a choice.
    let restore = Choice::AnswerMode {
        transcription_only: false,
    };
    published.update(
        Some(transcription.clone()),
        samples(Target::StartRequirements),
    );
    published.update_choices(vec![marked_choice(
        restore.clone(),
        "Use the connected AI",
        State::default(),
    )]);
    assert_eq!(published.invoke(old_start, &transcription), None);
    let answers = node_id(published.generation, NODE_COUNT);
    assert_eq!(
        published.invoke(answers, &transcription),
        Some(Invocation::Choice(restore))
    );
    assert_eq!(published.invoke(answers, &disconnected), None);
    assert_eq!(
        published.invoke(
            Target::StartMeeting.id(published.generation),
            &transcription
        ),
        Some(Invocation::Setup(Target::StartMeeting))
    );
}

#[test]
fn setup_start_needs_the_visible_painted_target_and_current_readiness() {
    let ready = Scope::Setup(Box::new(setup::Scope::fixture(None, true)));
    let blocked = Scope::Setup(Box::new(setup::Scope::fixture(None, false)));
    let mut published = Published::default();
    let bounds = Rect::new(2., 4., 36., 48.);
    let start = Target::StartMeeting;
    let samples = || one_sample(start, "Начать встречу", bounds);
    published.update(Some(ready.clone()), samples());
    let id = start.id(published.generation);
    let tree = published.tree();
    let node = &tree
        .nodes
        .iter()
        .find(|(target, _)| *target == id)
        .unwrap()
        .1;
    assert_eq!(node.label(), Some("Начать встречу"));
    assert_eq!(node.bounds(), Some(bounds));
    assert!(node.supports_action(Action::Click));
    assert_eq!(published.invoke(id, &blocked), None);
    assert_eq!(published.invoke(id, &ready), Some(Invocation::Setup(start)));

    published.update(Some(ready.clone()), empty_samples());
    assert_eq!(published.invoke(id, &ready), None);
    published.update(Some(ready.clone()), samples());
    assert_eq!(published.invoke(id, &ready), None);
    assert_eq!(
        published.invoke(start.id(published.generation), &ready),
        Some(Invocation::Setup(start)),
    );
}

#[test]
fn stale_model_cancel_cannot_cancel_a_replacement_download_at_the_same_location() {
    let first = Scope::Setup(Box::new(setup::Scope::fixture(
        Some(Arc::new(AtomicBool::new(false))),
        false,
    )));
    let replacement = Scope::Setup(Box::new(setup::Scope::fixture(
        Some(Arc::new(AtomicBool::new(false))),
        false,
    )));
    let mut published = Published::default();
    let cancel = Target::CancelModel;
    let samples = || one_sample(cancel, "Отменить", Rect::new(1., 1., 5., 6.));
    published.update(Some(first.clone()), samples());
    let id = cancel.id(published.generation);
    assert_eq!(
        published.invoke(id, &first),
        Some(Invocation::Setup(cancel))
    );
    assert_eq!(published.invoke(id, &replacement), None);
    published.update(Some(replacement.clone()), samples());
    assert_eq!(published.invoke(id, &replacement), None);
    assert_eq!(
        published.invoke(cancel.id(published.generation), &replacement),
        Some(Invocation::Setup(cancel))
    );
}

#[test]
fn editor_language_actions_are_bound_to_the_visible_saved_value_and_revision() {
    use freely_storage::{ApiAnswerProvider, ApiAnswerSettings, DesktopSettings};
    let selected = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "model".into());
    let editor = |revision, language: &str| {
        let mut saved = DesktopSettings::default();
        saved.api_answer = Some(selected.clone());
        saved.preferences.ai.answer_language = language.to_owned();
        Scope::Setup(Box::new(
            setup::Scope::answers_fixture(selected.clone(), revision).with_saved_settings(saved),
        ))
    };
    let initial = editor(2, "Serbian");
    let mut published = Published::default();
    let target = Target::NextAnswerLanguageEnglish;
    published.update(
        Some(initial.clone()),
        one_sample(target, "English", Rect::new(0., 0., 32., 12.)),
    );
    let id = target.id(published.generation);
    assert!(matches!(
        published.invoke(id, &initial),
        Some(Invocation::AnswerLanguage {
            owner: AnswerLanguageOwner::Editor { revision: 2, .. },
            expected,
            selected: "English"
        }) if expected == "Serbian"
    ));
    assert_eq!(published.invoke(id, &editor(3, "Serbian")), None);
    assert_eq!(published.invoke(id, &editor(2, "Russian")), None);
}

#[test]
fn preparation_publishes_its_rows_notes_and_model_choices() {
    use freely_storage::{CloudSpeechSettings, DesktopSettings, YandexSpeechKitRegion};

    let local = Scope::Setup(Box::new(setup::Scope::fixture(None, false)));
    for target in [
        Target::ChangeTranscription,
        Target::OpenMeetingContext,
        Target::GuideModelChoices,
    ] {
        assert_eq!(target.role(), Role::Button);
        assert_eq!(local.invocation(target), Some(Invocation::Setup(target)));
    }
    // The reason beside a blocked Start is read, never invoked.
    assert_eq!(Target::StartRequirements.role(), Role::Status);
    assert_eq!(local.invocation(Target::StartRequirements), None);
    assert_eq!(local.invocation(Target::StartMeeting), None);

    let mut saved = DesktopSettings::default();
    saved.cloud_speech = Some(CloudSpeechSettings::new_yandex(
        YandexSpeechKitRegion::Kazakhstan,
        "ru-RU".into(),
        "general:rc".into(),
    ));
    let cloud = Scope::Setup(Box::new(
        setup::Scope::fixture(None, false).with_saved_settings(saved),
    ));
    assert_eq!(cloud.invocation(Target::GuideModelChoices), None);
    assert_eq!(
        cloud.invocation(Target::ChangeTranscription),
        Some(Invocation::Setup(Target::ChangeTranscription))
    );

    let settings = Scope::Setup(Box::new(setup::Scope::settings_fixture(
        gpui::WindowId::from(0x100000001u64),
        Section::Audio,
        true,
        None,
    )));
    assert_eq!(settings.invocation(Target::ChangeTranscription), None);
    assert_eq!(settings.invocation(Target::OpenMeetingContext), None);
}

/// A painted choice row with its mark, as the bridge records it.
fn marked_choice(choice: Choice, label: &str, state: State) -> (Option<Choice>, Sample) {
    (
        Some(choice),
        Sample {
            bounds: Rect::new(4., 8., 160., 32.),
            label: label.to_owned(),
            value: None,
            state,
        },
    )
}

fn node_of(published: &Published, index: usize) -> Node {
    let id = node_id(published.generation, NODE_COUNT + index);
    published
        .tree()
        .nodes
        .into_iter()
        .find(|(node, _)| *node == id)
        .unwrap()
        .1
}

#[test]
fn context_editor_choices_are_bound_to_the_settings_window_and_meeting() {
    use crate::windows_app::accessibility::ContextEdit;
    use crate::windows_app::context_settings::Step;
    let settings = |window: u64| {
        Scope::Setup(Box::new(setup::Scope::settings_fixture(
            gpui::WindowId::from(window),
            Section::Context,
            false,
            None,
        )))
    };
    let shown = settings(0x100000001);
    let save = Choice::Context(ContextEdit {
        step: Step::Save,
        question: false,
    });
    let mut published = Published::default();
    published.update(Some(shown.clone()), empty_samples());
    published.update_choices(vec![marked_choice(
        save.clone(),
        "Save for next meeting",
        State::default(),
    )]);
    let node = node_of(&published, 0);
    assert_eq!(node.role(), Role::Button);
    assert_eq!(node.label(), Some("Save for next meeting"));
    assert!(node.supports_action(Action::Click));
    let id = node_id(published.generation, NODE_COUNT);
    assert_eq!(
        published.invoke(id, &shown),
        Some(Invocation::Choice(save.clone()))
    );
    // Another Settings window, or the action palette over it, never runs it.
    assert_eq!(published.invoke(id, &settings(0x200000001)), None);
    assert_eq!(published.invoke(id, &Scope::Actions), None);

    // A preset reads as a radio button with its state.
    let preset = Choice::Context(ContextEdit {
        step: Step::Preset(freely_storage::MeetingContextPreset::Interview),
        question: false,
    });
    published.update_choices(vec![marked_choice(
        preset.clone(),
        "Interview",
        State::marked(freely_desktop::kit::Mark::Radio, true),
    )]);
    let node = node_of(&published, 0);
    assert_eq!(node.role(), Role::RadioButton);
    assert_eq!(node.toggled(), Some(accesskit::Toggled::True));
    // The earlier Save node is retired with its generation.
    assert_eq!(published.invoke(id, &shown), None);

    // During a meeting the editor belongs to the expanded panel.
    let meeting = expanded_meeting();
    let scope = Scope::Meeting(meeting.clone());
    let mut published = Published::default();
    published.update(Some(scope.clone()), empty_samples());
    published.update_choices(vec![marked_choice(save.clone(), "Save", State::default())]);
    let id = node_id(published.generation, NODE_COUNT);
    assert_eq!(published.invoke(id, &scope), Some(Invocation::Choice(save)));
    for stale in [
        MeetingScope {
            compact: true,
            ..meeting.clone()
        },
        MeetingScope {
            can_control_panel: false,
            ..meeting.clone()
        },
        MeetingScope {
            identity: MeetingIdentity::Session(Uuid::new_v4()),
            ..meeting
        },
    ] {
        assert_eq!(published.invoke(id, &Scope::Meeting(stale)), None);
    }
}

#[test]
fn answer_editor_choices_are_bound_to_the_editor_and_its_revision() {
    use crate::windows_app::accessibility::{AnswerEditorChoice, AnswerStep};
    use freely_storage::{ApiAnswerProvider, ApiAnswerSettings};
    let saved = ApiAnswerSettings::new(ApiAnswerProvider::OpenAi, "model".into());
    let editor = |revision| {
        Scope::Setup(Box::new(setup::Scope::answers_fixture(
            saved.clone(),
            revision,
        )))
    };
    let shown = editor(1);
    let choice = |step, editor: u64, revision| {
        Choice::AnswerEditor(AnswerEditorChoice {
            step,
            editor: gpui::EntityId::from(editor),
            revision,
        })
    };
    let disconnect = choice(AnswerStep::Disconnect, 0x100000001, 1);
    let source = choice(
        AnswerStep::Source(crate::windows_app::answer_setup::AnswerSource::Custom),
        0x100000001,
        1,
    );
    let other_editor = choice(AnswerStep::OpenChatGpt, 0x200000001, 1);
    let mut published = Published::default();
    published.update(Some(shown.clone()), empty_samples());
    published.update_choices(vec![
        marked_choice(disconnect.clone(), "Disconnect · OpenAI", State::default()),
        marked_choice(
            source.clone(),
            "Custom server",
            State::marked(freely_desktop::kit::Mark::Radio, false),
        ),
        marked_choice(other_editor, "Use a ChatGPT plan", State::default()),
    ]);
    assert!(node_of(&published, 0).supports_action(Action::Click));
    let row = node_of(&published, 1);
    assert_eq!(row.role(), Role::RadioButton);
    assert_eq!(row.toggled(), Some(accesskit::Toggled::False));
    // A control drawn for another editor is read but never invoked.
    assert!(!node_of(&published, 2).supports_action(Action::Click));

    let generation = published.generation;
    let id = |index| node_id(generation, NODE_COUNT + index);
    assert_eq!(
        published.invoke(id(0), &shown),
        Some(Invocation::Choice(disconnect))
    );
    assert_eq!(
        published.invoke(id(1), &shown),
        Some(Invocation::Choice(source))
    );
    assert_eq!(published.invoke(id(2), &shown), None);
    // A new editor revision, or Settings without the editor, retires them.
    for stale in [
        editor(2),
        Scope::Setup(Box::new(setup::Scope::settings_fixture(
            gpui::WindowId::from(0x100000001u64),
            Section::Answers,
            true,
            None,
        ))),
    ] {
        assert_eq!(published.invoke(id(0), &stale), None);
        assert_eq!(published.invoke(id(1), &stale), None);
    }
}

#[test]
fn plan_editors_in_settings_publish_radio_check_and_disabled_controls() {
    use crate::windows_app::{chatgpt_settings, grok_build_settings};
    let settings = |window: u64| {
        Scope::Setup(Box::new(setup::Scope::settings_fixture(
            gpui::WindowId::from(window),
            Section::Answers,
            false,
            None,
        )))
    };
    let shown = settings(0x100000001);
    let account = Uuid::new_v4();
    let profile = Choice::ChatGpt(chatgpt_settings::Step::Account(account));
    let verify = Choice::ChatGpt(chatgpt_settings::Step::VerifyModel(account, "gpt-5".into()));
    let consent = Choice::GrokBuild(grok_build_settings::Step::AcceptUsage {
        model: "grok-4".into(),
        accept: true,
    });
    let back = Choice::GrokBuild(grok_build_settings::Step::Back);
    let radio = |on| State::marked(freely_desktop::kit::Mark::Radio, on);
    let english =
        crate::windows_app::view::Style::for_tests(freely_storage::InterfaceLanguage::English);
    let mut published = Published::default();
    published.update(Some(shown.clone()), empty_samples());
    published.update_choices(vec![
        marked_choice(back.clone(), "Back", State::default()),
        marked_choice(profile.clone(), "ChatGPT account 1", radio(true)),
        marked_choice(
            verify.clone(),
            &chatgpt_settings::verify_name(english, "GPT-5"),
            State::default(),
        ),
        marked_choice(
            consent.clone(),
            "Accept usage and possible charges",
            State::marked(freely_desktop::kit::Mark::Check, false),
        ),
        marked_choice(
            Choice::Unavailable,
            "Verify and use · grok-4 · Accept usage and possible charges first.",
            State::default(),
        ),
    ]);
    let back_node = node_of(&published, 0);
    assert_eq!(back_node.role(), Role::Button);
    assert!(back_node.supports_action(Action::Click));
    let account_row = node_of(&published, 1);
    assert_eq!(account_row.role(), Role::RadioButton);
    assert_eq!(account_row.toggled(), Some(accesskit::Toggled::True));
    // A model's Verify is a button, not a selection.
    let model_row = node_of(&published, 2);
    assert_eq!(model_row.role(), Role::Button);
    assert_eq!(model_row.toggled(), None);
    assert_eq!(model_row.label(), Some("Use this model · GPT-5"));
    assert!(model_row.supports_action(Action::Click));
    let consent_row = node_of(&published, 3);
    assert_eq!(consent_row.role(), Role::CheckBox);
    assert_eq!(consent_row.toggled(), Some(accesskit::Toggled::False));
    assert!(consent_row.supports_action(Action::Click));
    // The test gated by the consent keeps its name and reads as disabled.
    let gated = node_of(&published, 4);
    assert_eq!(gated.role(), Role::Button);
    assert!(gated.is_disabled());
    assert!(!gated.supports_action(Action::Click));

    let generation = published.generation;
    let id = |index| node_id(generation, NODE_COUNT + index);
    for (index, choice) in [(0, back), (1, profile), (2, verify), (3, consent)] {
        assert_eq!(
            published.invoke(id(index), &shown),
            Some(Invocation::Choice(choice))
        );
        // Another Settings window or a changed page never runs it.
        assert_eq!(published.invoke(id(index), &settings(0x200000001)), None);
        assert_eq!(
            published.invoke(
                id(index),
                &Scope::Setup(Box::new(setup::Scope::settings_fixture(
                    gpui::WindowId::from(0x100000001u64),
                    Section::Audio,
                    false,
                    None,
                )))
            ),
            None
        );
    }
    assert_eq!(published.invoke(id(4), &shown), None);

    // Saved settings that changed under the editor retire every step.
    let mut changed = freely_storage::DesktopSettings::default();
    changed.preferences.ai.requests_per_minute += 1;
    let changed = Scope::Setup(Box::new(
        setup::Scope::settings_fixture(
            gpui::WindowId::from(0x100000001u64),
            Section::Answers,
            false,
            None,
        )
        .with_saved_settings(changed),
    ));
    assert_eq!(published.invoke(id(1), &changed), None);

    // Ticking the consent draws the opposite step, which retires the node
    // that would tick it again; the test then becomes available.
    let untick = Choice::GrokBuild(grok_build_settings::Step::AcceptUsage {
        model: "grok-4".into(),
        accept: false,
    });
    let test = Choice::GrokBuild(grok_build_settings::Step::Verify("grok-4".into()));
    published.update_choices(vec![
        marked_choice(
            untick.clone(),
            "Accept usage and possible charges",
            State::marked(freely_desktop::kit::Mark::Check, true),
        ),
        marked_choice(test.clone(), "Verify and use · grok-4", State::default()),
    ]);
    assert_eq!(published.invoke(id(3), &shown), None);
    let consent_row = node_of(&published, 0);
    assert_eq!(consent_row.role(), Role::CheckBox);
    assert_eq!(consent_row.toggled(), Some(accesskit::Toggled::True));
    let generation = published.generation;
    let id = |index| node_id(generation, NODE_COUNT + index);
    assert_eq!(
        published.invoke(id(0), &shown),
        Some(Invocation::Choice(untick))
    );
    assert!(node_of(&published, 1).supports_action(Action::Click));
    assert_eq!(
        published.invoke(id(1), &shown),
        Some(Invocation::Choice(test))
    );
}

#[test]
fn plan_editors_in_the_main_window_publish_their_controls() {
    use crate::windows_app::capture_privacy::Status;
    use crate::windows_app::{chatgpt_settings, grok_build_settings};
    use freely_desktop::kit::Mark;
    use setup::Plan;
    let editor = |plan| Scope::Setup(Box::new(setup::Scope::plan_editor_fixture(plan)));
    let shown = editor(Plan::ChatGpt);
    let account = Uuid::new_v4();
    let privacy = Choice::Privacy(Status::default());
    let back = Choice::ChatGpt(chatgpt_settings::Step::Back);
    let profile = Choice::ChatGpt(chatgpt_settings::Step::Account(account));
    let mut published = Published::default();
    published.update(Some(shown.clone()), empty_samples());
    published.update_choices(vec![
        marked_choice(privacy.clone(), "Capture privacy", State::default()),
        marked_choice(back.clone(), "Back", State::default()),
        (
            None,
            Sample {
                bounds: Rect::new(4., 40., 160., 56.),
                label: "Signed in".to_owned(),
                value: None,
                state: State::default(),
            },
        ),
        marked_choice(
            profile.clone(),
            "ChatGPT account 1",
            State::marked(Mark::Radio, false),
        ),
        marked_choice(Choice::Unavailable, "Back", State::default()),
    ]);
    // The whole editor is published, not only the privacy switch.
    assert_eq!(published.tree().nodes.len(), 6);
    let back_node = node_of(&published, 1);
    assert_eq!(back_node.role(), Role::Button);
    assert!(back_node.supports_action(Action::Click));
    let text = node_of(&published, 2);
    assert_eq!(text.role(), Role::Label);
    assert_eq!(text.value(), Some("Signed in"));
    let account_row = node_of(&published, 3);
    assert_eq!(account_row.role(), Role::RadioButton);
    assert_eq!(account_row.toggled(), Some(accesskit::Toggled::False));
    assert!(account_row.supports_action(Action::Click));
    let unavailable = node_of(&published, 4);
    assert!(unavailable.is_disabled());
    assert!(!unavailable.supports_action(Action::Click));

    let generation = published.generation;
    let id = |index| node_id(generation, NODE_COUNT + index);
    for (index, choice) in [(0, privacy), (1, back), (3, profile)] {
        assert_eq!(
            published.invoke(id(index), &shown),
            Some(Invocation::Choice(choice))
        );
        // The panel without the editor, the other editor, the editor in
        // Settings, or changed saved settings never run it.
        let mut changed = freely_storage::DesktopSettings::default();
        changed.preferences.ai.requests_per_minute += 1;
        for stale in [
            Scope::PrivacyOnly,
            Scope::Actions,
            Scope::Setup(Box::new(setup::Scope::fixture(None, true))),
            editor(Plan::GrokBuild),
            Scope::Setup(Box::new(setup::Scope::settings_fixture(
                gpui::WindowId::from(0x100000001u64),
                Section::Answers,
                false,
                None,
            ))),
            Scope::Setup(Box::new(
                setup::Scope::plan_editor_fixture(Plan::ChatGpt).with_saved_settings(changed),
            )),
        ] {
            assert_eq!(published.invoke(id(index), &stale), None);
        }
    }
    assert_eq!(published.invoke(id(2), &shown), None);
    assert_eq!(published.invoke(id(4), &shown), None);

    // The Grok Build editor reads its consent as a check box and runs its
    // own steps only.
    let grok = editor(Plan::GrokBuild);
    let consent = Choice::GrokBuild(grok_build_settings::Step::AcceptUsage {
        model: "grok-4".into(),
        accept: true,
    });
    let disconnect = Choice::GrokBuild(grok_build_settings::Step::AskDisconnect("grok-4".into()));
    let english =
        crate::windows_app::view::Style::for_tests(freely_storage::InterfaceLanguage::English);
    let mut published = Published::default();
    published.update(Some(grok.clone()), empty_samples());
    published.update_choices(vec![
        marked_choice(
            disconnect.clone(),
            &grok_build_settings::disconnect_name(english, "grok-4"),
            State::default(),
        ),
        marked_choice(
            consent.clone(),
            "Accept usage and possible charges",
            State::marked(Mark::Check, false),
        ),
    ]);
    // The visible "Disconnect…" asks first; its name drops the ellipsis.
    assert_eq!(node_of(&published, 0).label(), Some("Disconnect · grok-4"));
    let consent_row = node_of(&published, 1);
    assert_eq!(consent_row.role(), Role::CheckBox);
    assert_eq!(consent_row.toggled(), Some(accesskit::Toggled::False));
    let generation = published.generation;
    let id = |index| node_id(generation, NODE_COUNT + index);
    for (index, choice) in [(0, disconnect), (1, consent)] {
        assert_eq!(
            published.invoke(id(index), &grok),
            Some(Invocation::Choice(choice))
        );
        assert_eq!(published.invoke(id(index), &shown), None);
        assert_eq!(published.invoke(id(index), &Scope::PrivacyOnly), None);
    }

    // The editor has no fixed control of its own: a receipt or a row of
    // Prepare never acts behind it.
    for plan in [Plan::ChatGpt, Plan::GrokBuild] {
        let page = editor(plan);
        for target in Target::ALL.iter().copied() {
            assert_eq!(page.invocation(target), None, "{target:?}");
        }
    }
}

#[test]
fn chatgpt_verify_and_try_again_are_buttons_narrator_can_press() {
    use crate::windows_app::view::Style;
    use crate::windows_app::{chatgpt_settings, grok_build_settings};
    use chatgpt_settings::Step;
    use freely_desktop::kit::Mark;
    use freely_storage::InterfaceLanguage;
    let shown = Scope::Setup(Box::new(setup::Scope::settings_fixture(
        gpui::WindowId::from(0x100000001u64),
        Section::Answers,
        false,
        None,
    )));
    let account = Uuid::new_v4();
    for language in [InterfaceLanguage::English, InterfaceLanguage::Russian] {
        let style = Style::for_tests(language);
        let pick = |en: &'static str, ru: &'static str| style.t(en, ru);
        let name = pick("ChatGPT account 1", "Аккаунт ChatGPT 1");

        // The step that puts a model to use stays a button Narrator can
        // press again, named for the model it is for.
        let verify = Choice::ChatGpt(Step::VerifyModel(account, "gpt-5".into()));
        let other = Choice::ChatGpt(Step::VerifyModel(account, "gpt-5-mini".into()));
        let mut published = Published::default();
        published.update(Some(shown.clone()), empty_samples());
        published.update_choices(vec![
            marked_choice(
                Choice::ChatGpt(Step::Account(account)),
                name,
                State::marked(Mark::Radio, true),
            ),
            marked_choice(
                verify.clone(),
                &chatgpt_settings::verify_name(style, "GPT-5"),
                State::default(),
            ),
            marked_choice(
                other.clone(),
                &chatgpt_settings::verify_name(style, "GPT-5 mini"),
                State::default(),
            ),
        ]);
        let in_use = node_of(&published, 1);
        assert_eq!(in_use.role(), Role::Button);
        // Nothing makes UI Automation offer a selection in place of Invoke.
        assert_eq!(in_use.toggled(), None);
        assert_eq!(in_use.is_selected(), None);
        assert_eq!(in_use.is_expanded(), None);
        assert!(in_use.supports_action(Action::Click));
        assert_eq!(
            in_use.label(),
            Some(pick(
                "Use this model · GPT-5",
                "Использовать модель · GPT-5",
            ))
        );
        assert_eq!(
            node_of(&published, 2).label(),
            Some(pick(
                "Use this model · GPT-5 mini",
                "Использовать модель · GPT-5 mini",
            ))
        );
        let generation = published.generation;
        let id = |index| node_id(generation, NODE_COUNT + index);
        assert_eq!(
            published.invoke(id(1), &shown),
            Some(Invocation::Choice(verify))
        );
        assert_eq!(
            published.invoke(id(2), &shown),
            Some(Invocation::Choice(other))
        );

        // The account's details failed to load. No account reads as
        // selected, so choosing it loads it again, and Try again sits on it.
        let profile = Choice::ChatGpt(Step::Account(account));
        let retry = Choice::ChatGpt(Step::RetryAccount(account));
        let disconnect = Choice::ChatGpt(Step::AskDisconnect(account));
        let grok = Choice::GrokBuild(grok_build_settings::Step::AskDisconnect("grok-4".into()));
        let mut published = Published::default();
        published.update(Some(shown.clone()), empty_samples());
        published.update_choices(vec![
            marked_choice(profile.clone(), name, State::marked(Mark::Radio, false)),
            marked_choice(
                retry.clone(),
                &chatgpt_settings::retry_name(style, name),
                State::default(),
            ),
            marked_choice(
                disconnect.clone(),
                &chatgpt_settings::disconnect_name(style, name),
                State::default(),
            ),
            marked_choice(
                grok.clone(),
                &grok_build_settings::disconnect_name(style, "grok-4"),
                State::default(),
            ),
        ]);
        let row = node_of(&published, 0);
        assert_eq!(row.role(), Role::RadioButton);
        assert_eq!(row.toggled(), Some(accesskit::Toggled::False));
        let try_again = node_of(&published, 1);
        assert_eq!(try_again.role(), Role::Button);
        assert_eq!(try_again.toggled(), None);
        assert!(try_again.supports_action(Action::Click));
        assert_eq!(
            try_again.label(),
            Some(format!("{} · {name}", pick("Try again", "Повторить")).as_str())
        );
        // The visible "Disconnect…" asks first; its name drops the ellipsis.
        assert_eq!(
            node_of(&published, 2).label(),
            Some(format!("{} · {name}", pick("Disconnect", "Отключить")).as_str())
        );
        assert_eq!(
            node_of(&published, 3).label(),
            Some(pick("Disconnect · grok-4", "Отключить · grok-4",))
        );
        let generation = published.generation;
        let id = |index| node_id(generation, NODE_COUNT + index);
        for (index, choice) in [(0, profile), (1, retry), (2, disconnect), (3, grok)] {
            assert_eq!(
                published.invoke(id(index), &shown),
                Some(Invocation::Choice(choice))
            );
        }
        // No composed name reads the visible ellipsis mid-name.
        for (_, node) in published.tree().nodes {
            let label = node.label().unwrap_or_default();
            assert!(!label.contains('…'), "{label}");
        }
    }
}

#[test]
fn answer_style_and_reasoning_segments_are_radio_buttons_bound_to_the_saved_options() {
    use freely_storage::{
        ApiAnswerProvider, ApiAnswerSettings, DesktopSettings, XaiReasoningEffort,
    };
    let window = gpui::WindowId::from(0x100000001u64);
    let mut xai = DesktopSettings::default();
    xai.api_answer = Some(ApiAnswerSettings::new(
        ApiAnswerProvider::Xai,
        "grok".into(),
    ));
    let settings = |section, can_navigate, saved: &DesktopSettings| {
        Scope::Setup(Box::new(
            setup::Scope::settings_fixture(window, section, can_navigate, None)
                .with_saved_settings(saved.clone()),
        ))
    };
    let answers = settings(Section::Answers, true, &xai);
    let mut published = Published::default();
    for (target, label, selected) in [
        (Target::AnswerStyleCode, "Answer style · Code", false),
        (Target::AnswerReasoningLow, "Reasoning · Low", true),
        (Target::AnswerReasoningHighest, "Reasoning · Highest", false),
    ] {
        let mut samples = empty_samples();
        samples[target as usize] = Some(Sample {
            bounds: Rect::new(1., 2., 60., 24.),
            label: label.to_owned(),
            value: None,
            state: State::marked(freely_desktop::kit::Mark::Radio, selected),
        });
        published.update(Some(answers.clone()), samples);
        let id = target.id(published.generation);
        let tree = published.tree();
        let node = &tree.nodes.iter().find(|(node, _)| *node == id).unwrap().1;
        assert_eq!(node.role(), Role::RadioButton);
        assert_eq!(node.label(), Some(label));
        assert_eq!(
            node.toggled(),
            Some(if selected {
                accesskit::Toggled::True
            } else {
                accesskit::Toggled::False
            })
        );
        // The value in use stays enabled; pressing it changes nothing.
        assert!(node.supports_action(Action::Click));
        assert_eq!(
            published.invoke(id, &answers),
            Some(Invocation::Setup(target))
        );
        let mut changed = xai.clone();
        changed.preferences.ai.reasoning_effort = XaiReasoningEffort::High;
        for stale in [
            settings(Section::Audio, true, &xai),
            settings(Section::Answers, false, &xai),
            settings(Section::Answers, true, &changed),
        ] {
            assert_eq!(published.invoke(id, &stale), None);
        }
    }
    // A connection without reasoning levels offers only the styles.
    let local = settings(Section::Answers, true, &DesktopSettings::default());
    assert_eq!(local.invocation(Target::AnswerReasoningHigh), None);
    assert_eq!(
        local.invocation(Target::AnswerStyleBrief),
        Some(Invocation::Setup(Target::AnswerStyleBrief))
    );
}
