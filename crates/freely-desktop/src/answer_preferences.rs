//! The two Settings surfaces use the same recipient disclosure, allowed edits
//! and compare-before-save checks. A running meeting keeps its own snapshot.
use freely_core::AnswerStyle;
use freely_storage::{ApiAnswerProvider, DesktopSettings, PreferencesError, XaiReasoningEffort};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Style,
    LowerRate,
    RaiseRate,
    EnableAutomatic,
    DisableAutomatic,
    EnableMicrophone,
    DisableMicrophone,
    EnableSpeculation,
    DisableSpeculation,
    LowerNormal,
    RaiseNormal,
    LowerDetailed,
    RaiseDetailed,
    Reasoning,
}

impl Action {
    const ALL: [Self; 14] = [
        Self::Style,
        Self::LowerRate,
        Self::RaiseRate,
        Self::EnableAutomatic,
        Self::DisableAutomatic,
        Self::EnableMicrophone,
        Self::DisableMicrophone,
        Self::EnableSpeculation,
        Self::DisableSpeculation,
        Self::LowerNormal,
        Self::RaiseNormal,
        Self::LowerDetailed,
        Self::RaiseDetailed,
        Self::Reasoning,
    ];

    pub fn label(self, russian: bool) -> &'static str {
        let (en, ru) = match self {
            Self::Style => ("Next answer style", "Следующий стиль ответа"),
            Self::LowerRate => ("−1 request/min", "−1 запрос/мин"),
            Self::RaiseRate => ("+1 request/min", "+1 запрос/мин"),
            Self::EnableAutomatic => (
                "Allow automatic answers and summaries",
                "Разрешить автоответы и итоги",
            ),
            Self::DisableAutomatic => ("Switch to manual only", "Только вручную"),
            Self::EnableMicrophone => {
                ("Allow microphone triggers", "Разрешить запуск от микрофона")
            }
            Self::DisableMicrophone => {
                ("Stop microphone triggers", "Отключить запуск от микрофона")
            }
            Self::EnableSpeculation => (
                "Allow early requests on partial speech",
                "Разрешить запросы до конца вопроса",
            ),
            Self::DisableSpeculation => {
                ("Wait for complete questions", "Дожидаться полного вопроса")
            }
            Self::LowerNormal => ("− Normal tokens", "− Токены ответа"),
            Self::RaiseNormal => ("+ Normal tokens", "+ Токены ответа"),
            Self::LowerDetailed => ("− Detailed tokens", "− Токены подробного ответа"),
            Self::RaiseDetailed => ("+ Detailed tokens", "+ Токены подробного ответа"),
            Self::Reasoning => ("Next reasoning level", "Следующий уровень рассуждений"),
        };
        if russian {
            ru
        } else {
            en
        }
    }
}

const CAPS: [usize; 9] = [128, 256, 512, 1024, 2048, 4096, 8192, 16384, 32768];

#[derive(Clone, Copy, PartialEq, Eq)]
struct TokenLimits {
    normal: usize,
    detailed: usize,
    normal_max: usize,
    detailed_max: usize,
}

impl TokenLimits {
    fn for_route(settings: &DesktopSettings) -> Option<Self> {
        let ai = &settings.preferences.ai;
        let (normal_max, detailed_max) = match settings.api_answer.as_ref().map(|api| api.provider)
        {
            Some(ApiAnswerProvider::Xai) => (32768, 32768),
            Some(
                ApiAnswerProvider::OpenAi
                | ApiAnswerProvider::Anthropic
                | ApiAnswerProvider::Gemini,
            ) => (1024, 4096),
            None if settings.local_answer.is_none() && settings.custom_answer.is_none() => {
                return None
            }
            _ => (256, 1024),
        };
        Some(Self {
            normal: ai.normal_output_tokens,
            detailed: ai.detailed_output_tokens,
            normal_max,
            detailed_max: detailed_max.min(ai.model_context_limit.saturating_sub(1024)),
        })
    }

    fn effective(self) -> (usize, usize) {
        (
            self.normal.min(self.normal_max),
            self.detailed.min(self.detailed_max),
        )
    }
}

fn step(value: usize, increase: bool, max: usize) -> Option<usize> {
    if increase {
        CAPS.into_iter().find(|&cap| cap > value && cap <= max)
    } else {
        CAPS.into_iter()
            .rev()
            .find(|&cap| cap < value && cap <= max)
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct Options {
    recipient: Option<[u8; 32]>,
    destination: Option<String>,
    automatic_supported: bool,
    automatic: bool,
    microphone: bool,
    speculative: bool,
    style: AnswerStyle,
    requests: usize,
    token_limits: Option<TokenLimits>,
    reasoning: Option<XaiReasoningEffort>,
}

impl Options {
    pub fn new(settings: &DesktopSettings) -> Self {
        let ai = &settings.preferences.ai;
        let destination = if let Some(api) = &settings.api_answer {
            Some(format!("{} · {}", api.provider.label(), api.model))
        } else if let Some(local) = &settings.local_answer {
            Some(format!("{} · {}", local.endpoint, local.model))
        } else if let Some(custom) = &settings.custom_answer {
            // Custom endpoint paths can contain private routing values.
            custom
                .endpoint
                .parsed_base()
                .map(|url| format!("{} · {}", url.origin().ascii_serialization(), custom.model))
        } else if let Some(plan) = &settings.chatgpt_answer {
            Some(format!(
                "OpenAI · ChatGPT {} · {}",
                &plan.account_id.to_string()[..8],
                plan.model_slug
            ))
        } else {
            settings
                .grok_build_answer
                .as_ref()
                .map(|grok| format!("Grok Build · {}", grok.model))
        };
        Self {
            recipient: settings.answer_recipient_id(),
            destination,
            automatic_supported: settings.can_automate_answers(),
            automatic: ai.automatic_answers,
            microphone: ai.local_speech_triggers_answers,
            speculative: ai.experimental_speculation,
            style: ai.answer_style,
            requests: ai.requests_per_minute,
            token_limits: TokenLimits::for_route(settings),
            reasoning: settings
                .api_answer
                .as_ref()
                .filter(|api| api.provider == ApiAnswerProvider::Xai)
                .map(|_| ai.reasoning_effort),
        }
    }

    pub fn actions(&self) -> impl Iterator<Item = Action> + '_ {
        Action::ALL
            .into_iter()
            .filter(|&action| self.allows(action))
    }

    pub fn allows(&self, action: Action) -> bool {
        use Action::*;
        match action {
            Style => true,
            LowerRate => self.requests > 1,
            RaiseRate => self.requests < 120,
            EnableAutomatic => {
                self.automatic_supported
                    && !self.automatic
                    && self.destination.is_some()
                    && self.recipient.is_some()
            }
            DisableAutomatic => self.automatic,
            EnableMicrophone => self.automatic_supported && self.automatic && !self.microphone,
            DisableMicrophone => self.automatic && self.microphone,
            EnableSpeculation => self.automatic && self.automatic_supported && !self.speculative,
            DisableSpeculation => self.automatic && self.speculative,
            LowerNormal | RaiseNormal | LowerDetailed | RaiseDetailed => {
                self.next_cap(action).is_some()
            }
            Reasoning => self.reasoning.is_some(),
        }
    }

    fn next_cap(&self, action: Action) -> Option<usize> {
        let limits = self.token_limits?;
        let (normal, detailed) = limits.effective();
        match action {
            Action::LowerNormal | Action::RaiseNormal => {
                step(normal, action == Action::RaiseNormal, limits.normal_max)
            }
            Action::LowerDetailed | Action::RaiseDetailed => step(
                detailed,
                action == Action::RaiseDetailed,
                limits.detailed_max,
            ),
            _ => None,
        }
    }

    pub fn apply(
        &self,
        action: Action,
        settings: &mut DesktopSettings,
    ) -> Result<(), PreferencesError> {
        if !self.allows(action) || *self != Self::new(settings) {
            return Err(PreferencesError::InvalidConfiguration);
        }
        use Action::*;
        let ai = &mut settings.preferences.ai;
        match action {
            Style => {
                let index = AnswerStyle::ALL
                    .iter()
                    .position(|style| *style == self.style)
                    .unwrap();
                ai.answer_style = AnswerStyle::ALL[(index + 1) % AnswerStyle::ALL.len()];
            }
            LowerRate => ai.requests_per_minute -= 1,
            RaiseRate => ai.requests_per_minute += 1,
            EnableAutomatic | DisableMicrophone => settings.approve_automatic_answers(false)?,
            EnableMicrophone => settings.approve_automatic_answers(true)?,
            EnableSpeculation | DisableSpeculation => {
                settings.set_speculative_answers(action == EnableSpeculation)?
            }
            DisableAutomatic => settings.disable_automatic_answers(),
            LowerNormal | RaiseNormal => ai.normal_output_tokens = self.next_cap(action).unwrap(),
            LowerDetailed | RaiseDetailed => {
                ai.detailed_output_tokens = self.next_cap(action).unwrap()
            }
            Reasoning => {
                use XaiReasoningEffort::*;
                ai.reasoning_effort = match ai.reasoning_effort {
                    Low => Medium,
                    Medium => High,
                    High => Xhigh,
                    Xhigh => Low,
                };
            }
        }
        Ok(())
    }

    pub fn summary(&self, russian: bool) -> String {
        let style = if russian {
            match self.style {
                AnswerStyle::Concise => "кратко",
                AnswerStyle::Normal => "обычный",
                AnswerStyle::Technical => "технический",
                AnswerStyle::Bullet => "по пунктам",
                AnswerStyle::Explanatory => "с объяснением",
                AnswerStyle::Code => "код",
            }
        } else {
            self.style.raw_value()
        };
        let mut lines = vec![if russian {
            format!(
                "Со следующей встречи · стиль {style} · до {} запросов в минуту",
                self.requests
            )
        } else {
            format!(
                "From the next meeting · {style} style · up to {} requests per minute",
                self.requests
            )
        }];
        if let Some(limits) = self.token_limits {
            let (normal, detailed) = limits.effective();
            lines.push(if russian {
                format!("Для этого подключения · до {normal} токенов ответа, до {detailed} для подробного. Изменения применяются ко всем моделям с учётом их лимитов.")
            } else {
                format!("This connection · up to {normal} tokens for normal answers and {detailed} for detailed answers. Changes apply across models, subject to their limits.")
            });
        }
        if let Some(reasoning) = self.reasoning {
            lines.push(format!(
                "{} · {}",
                if russian {
                    "Рассуждения xAI"
                } else {
                    "xAI reasoning"
                },
                reasoning.raw_value()
            ));
        }
        if let Some(destination) = &self.destination {
            lines.push(format!(
                "{} · {destination}",
                if russian {
                    "Получатель"
                } else {
                    "Recipient"
                }
            ));
            if self.automatic_supported {
                lines.push(if russian {
                    "При включении вопросы из звука встречи запускают ответы. Фрагменты расшифровки и контекст отправляются автоматически, включая фоновую подготовку итогов. Возможны списания или расход лимита плана."
                } else {
                    "When enabled, meeting audio questions trigger answers. Relevant transcript and context are sent automatically, including for background summaries. Requests can use plan limits or incur charges."
                }.into());
            }
            let (en, ru) = if self.automatic && self.microphone {
                (
                    "Automatic · meeting audio and microphone triggers",
                    "Автоматически · звук встречи и микрофон",
                )
            } else if self.automatic {
                (
                    "Automatic · meeting audio triggers only",
                    "Автоматически · только звук встречи",
                )
            } else {
                ("Manual only", "Только вручную")
            };
            lines.push(if russian { ru } else { en }.into());
            if self.automatic {
                let (en, ru) = if self.speculative {
                    ("Experimental early requests are on. Partial meeting questions may be sent and billed before the speaker finishes.",
                     "Ранние запросы включены. Часть вопроса может быть отправлена и оплачена до конца реплики.")
                } else {
                    ("Early requests can send partial questions before the speaker finishes. Cancelled requests may still incur charges.",
                     "Дополнительная функция позволяет отправлять вопрос до конца реплики. Даже отменённые запросы могут быть платными.")
                };
                lines.push(if russian { ru } else { en }.into());
            }
        }
        lines.join("\n")
    }
}

#[cfg(test)]
mod tests {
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
}
