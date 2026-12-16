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
fn profile_actions_require_the_same_window_and_draft() {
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
    let target = Target::ProfileConfirm;
    published.update(
        Some(current.clone()),
        one_sample(target, "Remove from draft", Rect::new(1., 2., 180., 24.)),
    );
    let id = target.id(published.generation);
    assert_eq!(
        published.invoke(id, &current),
        Some(Invocation::Setup(target))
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
    for target in [Target::OpenShortcuts]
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
    });
    published.update(Some(Scope::Actions), overlay);
    let tree = published.tree();
    assert_eq!(tree.nodes.len(), 2);
    assert_eq!(tree.nodes[0].1.live(), Some(Live::Polite));
    assert_eq!(published.invoke(start, &Scope::Actions), None);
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
    let label = "Save diagnostic report";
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
    let ready = setup::Scope::fixture(None, true);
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
    let restore = Target::UseSavedAnswerModel;
    published.update(Some(transcription.clone()), samples(restore));
    assert_eq!(published.invoke(old_start, &transcription), None);
    assert_eq!(
        published.invoke(restore.id(published.generation), &transcription),
        Some(Invocation::Setup(restore))
    );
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
