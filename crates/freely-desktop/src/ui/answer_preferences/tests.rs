use super::*;
use freely_storage::{ApiAnswerSettings, GrokBuildAnswerSettings};

#[test]
fn automatic_answers_and_microphone_are_separate_choices_bound_to_the_shown_connection() {
    let mut settings = DesktopSettings::default();
    assert!(!Options::new(&settings).allows(Action::EnableAutomatic));
    settings.api_answer = Some(ApiAnswerSettings::new(
        ApiAnswerProvider::Xai,
        "exact".into(),
    ));
    let shown = Options::new(&settings);
    assert!(!shown.allows(Action::EnableMicrophone));
    assert!(!shown.allows(Action::EnableSpeculation));
    assert!(shown.summary(false).contains("exact"));
    let mut replacement = settings.clone();
    replacement.api_answer = Some(ApiAnswerSettings::new(
        ApiAnswerProvider::Xai,
        "exact".into(),
    ));
    assert!(shown
        .apply(Action::EnableAutomatic, &mut replacement)
        .is_err());
    assert!(!replacement.preferences.ai.automatic_answers);
    shown.apply(Action::EnableAutomatic, &mut settings).unwrap();
    assert!(settings.preferences.ai.automatic_answers);
    assert!(!settings.preferences.ai.local_speech_triggers_answers);
    assert!(!settings.preferences.ai.experimental_speculation);
    Options::new(&settings)
        .apply(Action::EnableSpeculation, &mut settings)
        .unwrap();
    assert!(settings.preferences.ai.experimental_speculation);
    Options::new(&settings)
        .apply(Action::EnableMicrophone, &mut settings)
        .unwrap();
    assert!(!settings.preferences.ai.experimental_speculation);
    assert!(settings.preferences.ai.local_speech_triggers_answers);
    Options::new(&settings)
        .apply(Action::DisableAutomatic, &mut settings)
        .unwrap();
    assert!(!settings.preferences.ai.local_speech_triggers_answers);
    assert!(!settings.preferences.ai.automatic_answers);
    settings
        .select_grok_build_answer(Some(GrokBuildAnswerSettings {
            model: "grok-4.7".into(),
        }))
        .unwrap();
    let manual = Options::new(&settings);
    assert!(!manual.allows(Action::EnableAutomatic));
    assert!(!manual.allows(Action::Reasoning));
    assert!(!manual.allows(Action::LowerDetailed));
}

#[test]
fn normal_and_detailed_outputs_both_leave_room_for_input() {
    let mut settings = DesktopSettings::default();
    settings.api_answer = Some(ApiAnswerSettings::new(
        ApiAnswerProvider::Xai,
        "verified".into(),
    ));
    let ai = &mut settings.preferences.ai;
    ai.model_context_limit = 4096;
    ai.normal_output_tokens = 2048;
    ai.detailed_output_tokens = 2048;
    let shown = Options::new(&settings);
    assert!(!shown.allows(Action::RaiseDetailed));
    assert!(!shown.allows(Action::RaiseNormal));
    // A legacy profile may already reserve all of the context for normal answers.
    settings.preferences.ai.normal_output_tokens = 4096;
    let legacy = Options::new(&settings);
    assert_eq!(legacy.token_limits.unwrap().effective(), (2048, 2048));
    legacy.apply(Action::LowerNormal, &mut settings).unwrap();
    assert_eq!(settings.preferences.ai.normal_output_tokens, 1024);
}

#[test]
fn style_and_request_limits_remain_bounded_and_output_steps_change_effective_caps() {
    let mut settings = DesktopSettings::default();
    for expected in AnswerStyle::ALL.into_iter().cycle().skip(1).take(6) {
        Options::new(&settings)
            .apply(Action::Style, &mut settings)
            .unwrap();
        assert_eq!(settings.preferences.ai.answer_style, expected);
    }
    settings.preferences.ai.requests_per_minute = 1;
    assert!(!Options::new(&settings).allows(Action::LowerRate));
    settings.preferences.ai.requests_per_minute = 119;
    Options::new(&settings)
        .apply(Action::RaiseRate, &mut settings)
        .unwrap();
    assert_eq!(settings.preferences.ai.requests_per_minute, 120);
    assert!(!Options::new(&settings).allows(Action::RaiseRate));
    for (provider, normal, detailed) in [
        (ApiAnswerProvider::Xai, 4096, 8192),
        (ApiAnswerProvider::Gemini, 1024, 4096),
        (ApiAnswerProvider::Groq, 256, 1024),
    ] {
        let mut selected = settings.clone();
        selected.api_answer = Some(ApiAnswerSettings::new(provider, "verified".into()));
        let state = Options::new(&selected);
        assert_eq!(
            state.allows(Action::Reasoning),
            provider == ApiAnswerProvider::Xai
        );
        assert_eq!(state.token_limits.unwrap().effective(), (normal, detailed));
        state.apply(Action::LowerNormal, &mut selected).unwrap();
        Options::new(&selected)
            .apply(Action::LowerDetailed, &mut selected)
            .unwrap();
        assert_eq!(selected.preferences.ai.normal_output_tokens, normal / 2);
        assert_eq!(selected.preferences.ai.detailed_output_tokens, detailed / 2);
    }
}
