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
    assert!(manual.reasoning().is_none());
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
fn request_limits_remain_bounded_and_output_steps_change_effective_caps() {
    let mut settings = DesktopSettings::default();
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
            state.reasoning().is_some(),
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

#[test]
fn request_limit_moves_in_steps_of_ten_within_its_bounds() {
    let mut settings = DesktopSettings::default();
    for (start, raise, expected) in [
        (12, true, 20),
        (12, false, 10),
        (10, false, 1),
        (1, true, 10),
        (115, true, 120),
        (5, false, 1),
    ] {
        settings.preferences.ai.requests_per_minute = start;
        let action = if raise {
            Action::RaiseRate
        } else {
            Action::LowerRate
        };
        Options::new(&settings)
            .apply(action, &mut settings)
            .unwrap();
        assert_eq!(settings.preferences.ai.requests_per_minute, expected);
    }
}

#[test]
fn direct_choices_show_their_values_and_reject_stale_or_unoffered_values() {
    let mut settings = DesktopSettings::default();
    settings.api_answer = Some(ApiAnswerSettings::new(
        ApiAnswerProvider::OpenAi,
        "verified".into(),
    ));
    let shown = Options::new(&settings);
    assert_eq!(shown.token_caps(), Some((1024, 4096)));
    assert_eq!(shown.cap_choices(false), vec![128, 256, 512, 1024]);
    assert_eq!(shown.cap_choices(true), vec![512, 1024, 2048, 4096]);
    assert!(!shown.allows_choice(Choice::NormalCap(1024)));
    assert!(!shown.allows_choice(Choice::NormalCap(2048)));
    assert!(!shown.allows_choice(Choice::Reasoning(XaiReasoningEffort::High)));
    assert!(!shown.allows_choice(Choice::Style(shown.style())));
    shown
        .choose(Choice::Style(AnswerStyle::Code), &mut settings)
        .unwrap();
    assert_eq!(settings.preferences.ai.answer_style, AnswerStyle::Code);
    // The form showed the previous style, so a second choice from it is stale.
    assert!(shown.choose(Choice::NormalCap(512), &mut settings).is_err());
    let current = Options::new(&settings);
    current
        .choose(Choice::NormalCap(512), &mut settings)
        .unwrap();
    assert_eq!(settings.preferences.ai.normal_output_tokens, 512);
    assert_eq!(Options::new(&settings).token_caps(), Some((512, 4096)));

    settings.api_answer = Some(ApiAnswerSettings::new(
        ApiAnswerProvider::Xai,
        "verified".into(),
    ));
    let xai = Options::new(&settings);
    assert!(xai.reasoning().is_some());
    let reasoning = xai.reasoning().unwrap();
    assert!(xai.summary(false).contains(&format!(
        "xAI reasoning: {}",
        reasoning_label(reasoning, false)
    )));
    assert!(xai.summary(true).contains("Рассуждения xAI: "));
    assert!(!xai.summary(false).contains(reasoning.raw_value()));
    let level = REASONING_LEVELS
        .into_iter()
        .find(|level| Some(*level) != xai.reasoning())
        .unwrap();
    xai.choose(Choice::Reasoning(level), &mut settings).unwrap();
    assert_eq!(settings.preferences.ai.reasoning_effort, level);
    // A value below the offered steps stays selectable as the current one.
    assert!(Options::new(&settings).cap_choices(false).contains(&512));
}

#[test]
fn disclosures_sit_beside_the_options_they_describe() {
    let mut settings = DesktopSettings::default();
    assert!(Options::new(&settings)
        .automatic_disclosure(false)
        .is_none());
    settings.api_answer = Some(ApiAnswerSettings::new(
        ApiAnswerProvider::Xai,
        "exact".into(),
    ));
    let shown = Options::new(&settings);
    let automatic = shown.automatic_disclosure(false).unwrap();
    assert!(automatic.contains("or cost money"));
    assert!(shown.summary(false).contains(automatic));
    assert!(shown.speculation_disclosure(true).contains("платными"));
    for style in AnswerStyle::ALL {
        assert!(!style_label(style, false).is_empty());
        assert!(!style_label(style, true).is_empty());
    }
}

#[test]
fn answer_lengths_read_as_names_and_words_while_tokens_stay_stored() {
    assert_eq!(approximate_words(128), 100);
    assert_eq!(approximate_words(256), 190);
    assert_eq!(approximate_words(1024), 770);
    assert_eq!(approximate_words(4096), 3070);
    assert_eq!(approximate_words(32768), 24580);
    assert_eq!(about_words(1024, false), "about 770 words");
    assert_eq!(about_words(1024, true), "около 770 слов");

    let mut settings = DesktopSettings::default();
    settings.api_answer = Some(ApiAnswerSettings::new(
        ApiAnswerProvider::OpenAi,
        "verified".into(),
    ));
    let shown = Options::new(&settings);
    let names: Vec<_> = shown
        .cap_choices(true)
        .into_iter()
        .map(|cap| shown.length_name(cap, true, false))
        .collect();
    assert_eq!(names, ["Short", "Medium", "Long", "Longest"]);
    assert_eq!(shown.length_name(4096, true, true), "Самый длинный");
    assert_eq!(shown.length_name(128, false, true), "Короткий");
    // A saved value between the steps is named by its size.
    assert_eq!(shown.length_name(300, false, false), "About 230 words");
    let summary = shown.summary(false);
    assert!(
        summary.contains("normal answers about 770 words"),
        "{summary}"
    );
    assert!(!summary.contains("tokens"), "{summary}");
    assert!(!shown.summary(true).contains("токен"));
    // Style names come from the labels, never the stored values.
    assert!(
        summary.contains(&format!("Style: {}", style_label(shown.style, false))),
        "{summary}"
    );
    assert!(shown.summary(true).contains("Стиль ответа: "));
    assert_eq!(Action::LowerNormal.label(false), "Shorter normal answers");
    assert_eq!(
        Action::RaiseDetailed.label(true),
        "Подробные ответы длиннее"
    );

    // Choosing by name still stores the token value.
    Options::new(&settings)
        .choose(Choice::NormalCap(512), &mut settings)
        .unwrap();
    assert_eq!(settings.preferences.ai.normal_output_tokens, 512);
}

#[test]
fn the_chatgpt_recipient_names_the_model_without_the_account_id() {
    let account_id = uuid::Uuid::from_u128(0x0123_4567_89ab_cdef_0123_4567_89ab_cdef);
    let mut settings = DesktopSettings::default();
    settings.chatgpt_answer = Some(freely_storage::ChatGptPlanAnswerSettings {
        account_id,
        model_slug: "gpt-5.5".into(),
    });
    let shown = Options::new(&settings);
    assert_eq!(shown.destination(), Some("OpenAI · ChatGPT · gpt-5.5"));
    for russian in [false, true] {
        let summary = shown.summary(russian);
        assert!(summary.contains("OpenAI · ChatGPT · gpt-5.5"));
        assert!(!summary.contains(&account_id.to_string()[..8]));
    }
}
