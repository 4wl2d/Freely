use freely_core::{
    AudioSource, ConversationTurn, IntentHeuristics, QuestionDetector, QuestionTrigger, SegmentId,
    TurnId,
};

#[test]
fn russian_requests_survive_missing_punctuation_and_mixed_technical_terms() {
    for question in [
        "Как работает этот API?",
        "Что выделено на ЭКРАНЕ?",
        "Что меняется на этом графике?",
        "Сколько памяти занимает GPUI",
        "Можно ли обновить SDK",
        "В чём разница между SwiftUI и GPUI?",
        "Когда релиз?",
        "А что делать, если токен истёк?",
        "Какой вариант выбрать для Windows?",
        "Можете подсказать, где найти документацию",
        "Не могли бы вы объяснить, как это работает?",
        "Тесты завершились. Почему не работает cache invalidation?",
    ] {
        assert_eq!(
            IntentHeuristics::classify(question, false),
            Some(QuestionTrigger::Interrogative),
            "{question}"
        );
    }
    for request in [
        "Поясни второй слайд",
        "Сравните SwiftUI и GPUI",
        "Пожалуйста, опишите алгоритм",
        "Покажите, пожалуйста, пример",
    ] {
        assert_eq!(
            IntentHeuristics::classify(request, false),
            Some(QuestionTrigger::Imperative),
            "{request}"
        );
    }
}

#[test]
fn spoken_yes_no_questions_require_direct_address_and_interrogative_evidence() {
    for question in [
        "Вы проверяли этот сценарий?",
        "Ты уже работал с WebRTC?",
        "У вас есть план отката?",
        "Тебе нужен доступ к репозиторию?",
        "Подскажите, не будет ли задержки?",
        "Насколько быстро обновляется кэш",
        "С какими проблемами вы столкнулись?",
        "О чём договаривались на встрече?",
    ] {
        assert!(
            IntentHeuristics::classify(question, false).is_some(),
            "{question}"
        );
    }
    for statement in [
        "Вы проверяли этот сценарий.",
        "Ты уже работал с WebRTC",
        "У вас есть план отката",
        "Вы спросили, как включить микрофон?",
        "Вы же проверяли этот сценарий?",
        "Он уже работал с WebRTC?",
    ] {
        assert!(
            IntentHeuristics::classify(statement, false).is_none(),
            "{statement}"
        );
    }
}

#[test]
fn russian_reports_quotes_rhetorical_and_conditional_phrases_do_not_request_help() {
    for statement in [
        "Он спросил, как работает этот API?",
        "Она сказала: «Покажи второй слайд».",
        "«Как вы это сделали?»",
        "Я не знаю, когда выйдет обновление",
        "Мы обсуждали, можно ли заменить API.",
        "Когда придут результаты, мы их обсудим.",
        "Как только сборка закончится, мы проверим её.",
        "Как обычно тесты прошли",
        "Как мы и договаривались, релиз в четверг.",
        "Как я уже говорил, обновление готово.",
        "Если к вечеру не успеем, перенесём релиз.",
        "Вы можете посмотреть запись позже.",
        "Можете не отвечать на этот вопрос.",
        "Что тут ещё сказать?",
        "Кому это нужно?",
        "Сколько можно повторять?",
        "Что касается этого API, он будет доступен завтра.",
        "Кто бы мог подумать?",
        "Разве это не очевидно?",
        "Кто же этого не знает?",
        "Риторический вопрос: почему мы не начали раньше?",
        "Это уже работает?",
        "Хорошо?",
    ] {
        for prior in [false, true] {
            assert_eq!(
                IntentHeuristics::classify(statement, prior),
                None,
                "{statement}"
            );
        }
    }
}

#[test]
fn follow_up_requires_a_prior_question_and_keeps_source_and_revision_fences() {
    for short in ["А почему?", "Почему нет?", "Что дальше?"] {
        assert_eq!(IntentHeuristics::classify(short, false), None);
        assert_eq!(
            IntentHeuristics::classify(short, true),
            Some(QuestionTrigger::FollowUp)
        );
    }
    assert_eq!(
        IntentHeuristics::classify("А если сеть недоступна?", true),
        Some(QuestionTrigger::FollowUp)
    );
    let mut detector = QuestionDetector::default();
    let mut turn = ConversationTurn {
        id: TurnId::new(),
        source: AudioSource::LocalUser,
        segment_ids: vec![SegmentId::new()],
        revision: 1,
        source_revision_fingerprint: 1,
        start_time: 0.0,
        end_time: 2.0,
        text: "Как работает этот API?".into(),
        is_final: true,
        is_stable: true,
        possible_cross_source_duplicate: false,
        has_audio_gap: false,
    };
    assert!(detector.evaluate(std::slice::from_ref(&turn)).0.is_none());
    turn.source = AudioSource::SystemAudio;
    let first = detector.evaluate(std::slice::from_ref(&turn)).0.unwrap();
    turn.id = TurnId::new();
    turn.segment_ids = vec![SegmentId::new()];
    turn.start_time = 3.0;
    turn.end_time = 4.0;
    turn.text = "А почему?".into();
    let next = detector.evaluate(std::slice::from_ref(&turn)).0.unwrap();
    assert_eq!(next.trigger_reason, QuestionTrigger::FollowUp);
    assert_eq!(next.related_prior_question, Some(first.id));
    assert_eq!(next.antecedent.as_deref(), Some(first.text.as_str()));
    turn.revision += 1;
    turn.text = "Он спросил, а почему?".into();
    let (replacement, invalidated) = detector.evaluate(&[turn]);
    assert!(replacement.is_none());
    assert_eq!(invalidated, vec![next.id]);
}
