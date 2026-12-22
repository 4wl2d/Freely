//! The two Settings surfaces use the same recipient disclosure, allowed edits
//! and compare-before-save checks. A running meeting keeps its own snapshot.
use freely_core::AnswerStyle;
use freely_llm::OutputTokenLimits;
use freely_storage::{ApiAnswerProvider, DesktopSettings, PreferencesError, XaiReasoningEffort};

/// A step a form takes from the saved value. Style and reasoning are picked
/// directly instead, as a [`Choice`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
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
}

impl Action {
    const ALL: [Self; 12] = [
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
    ];

    pub fn label(self, russian: bool) -> &'static str {
        let (en, ru) = match self {
            Self::LowerRate => ("Fewer requests per minute", "Меньше запросов в минуту"),
            Self::RaiseRate => ("More requests per minute", "Больше запросов в минуту"),
            Self::EnableAutomatic => (
                "Allow automatic answers and summaries",
                "Разрешить автоматические ответы и итоги",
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
            Self::LowerNormal => ("Shorter normal answers", "Обычные ответы короче"),
            Self::RaiseNormal => ("Longer normal answers", "Обычные ответы длиннее"),
            Self::LowerDetailed => ("Shorter detailed answers", "Подробные ответы короче"),
            Self::RaiseDetailed => ("Longer detailed answers", "Подробные ответы длиннее"),
        };
        if russian {
            ru
        } else {
            en
        }
    }
}

const CAPS: [usize; 9] = [128, 256, 512, 1024, 2048, 4096, 8192, 16384, 32768];

/// The request limit moves in steps of ten, between one and 120 per minute.
pub const RATE_STEP: usize = 10;
const RATE_LIMIT: usize = 120;
/// A form shows at most this many answer-length choices for one kind of answer.
const CAP_CHOICES: usize = 4;

/// About how many words fit in an answer of `tokens`: three words for every
/// four tokens, rounded to ten. Settings keep and send tokens; people read
/// words.
pub fn approximate_words(tokens: usize) -> usize {
    (tokens.saturating_mul(3).saturating_add(20) / 40 * 10).max(10)
}

/// "about 770 words" or "около 770 слов". Every multiple of ten takes the
/// same Russian plural.
pub fn about_words(tokens: usize, russian: bool) -> String {
    let words = approximate_words(tokens);
    if russian {
        format!("около {words} слов")
    } else {
        format!("about {words} words")
    }
}

/// Plain names for the answer-length steps a form offers, shortest first.
const LENGTH_NAMES: [(&str, &str); CAP_CHOICES] = [
    ("Short", "Короткий"),
    ("Medium", "Средний"),
    ("Long", "Длинный"),
    ("Longest", "Самый длинный"),
];

fn next_rate(requests: usize, increase: bool) -> usize {
    if increase {
        (requests / RATE_STEP + 1) * RATE_STEP
    } else {
        requests.div_ceil(RATE_STEP).saturating_sub(1) * RATE_STEP
    }
    .clamp(1, RATE_LIMIT)
}

/// A value picked directly in a form, rather than stepped by an [`Action`].
/// Each choice is checked against the values the form showed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Choice {
    Style(AnswerStyle),
    NormalCap(usize),
    DetailedCap(usize),
    Reasoning(XaiReasoningEffort),
}

/// The order and names of the reasoning levels a form offers.
pub const REASONING_LEVELS: [XaiReasoningEffort; 4] = [
    XaiReasoningEffort::Low,
    XaiReasoningEffort::Medium,
    XaiReasoningEffort::High,
    XaiReasoningEffort::Xhigh,
];

pub fn style_label(style: AnswerStyle, russian: bool) -> &'static str {
    let (en, ru) = match style {
        AnswerStyle::Concise => ("Brief", "Кратко"),
        AnswerStyle::Normal => ("Normal", "Обычно"),
        AnswerStyle::Technical => ("Technical", "Технично"),
        AnswerStyle::Bullet => ("Points", "Пункты"),
        AnswerStyle::Explanatory => ("Explain", "Объяснять"),
        AnswerStyle::Code => ("Code", "Код"),
    };
    if russian {
        ru
    } else {
        en
    }
}

pub fn reasoning_label(level: XaiReasoningEffort, russian: bool) -> &'static str {
    let (en, ru) = match level {
        XaiReasoningEffort::Low => ("Low", "Низкий"),
        XaiReasoningEffort::Medium => ("Medium", "Средний"),
        XaiReasoningEffort::High => ("High", "Высокий"),
        XaiReasoningEffort::Xhigh => ("Highest", "Максимум"),
    };
    if russian {
        ru
    } else {
        en
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct TokenLimits {
    // Comparing the saved values also rejects edits from a stale settings window
    // when both the previous and current choice exceed the provider limit.
    saved: OutputTokenLimits,
    current: OutputTokenLimits,
    maximum: OutputTokenLimits,
}

impl TokenLimits {
    fn for_route(settings: &DesktopSettings) -> Option<Self> {
        let provider = if let Some(api) = &settings.api_answer {
            OutputTokenLimits::for_api(api.provider)
        } else if settings.local_answer.is_some() {
            OutputTokenLimits::local()
        } else if settings.custom_answer.is_some() {
            OutputTokenLimits::custom()
        } else {
            // The subscription clients control their own completion lengths.
            return None;
        };
        let ai = &settings.preferences.ai;
        let context = ai.max_output_tokens();
        Some(Self {
            saved: OutputTokenLimits {
                normal: ai.normal_output_tokens,
                detailed: ai.detailed_output_tokens,
            },
            current: provider.capped_by(ai),
            maximum: OutputTokenLimits {
                normal: provider.normal.min(context),
                detailed: provider.detailed.min(context),
            },
        })
    }

    fn effective(self) -> (usize, usize) {
        (self.current.normal, self.current.detailed)
    }

    /// The largest few steps the route allows, shortest first.
    fn steps(self, detailed: bool) -> Vec<usize> {
        let maximum = if detailed {
            self.maximum.detailed
        } else {
            self.maximum.normal
        };
        let allowed: Vec<_> = CAPS.into_iter().filter(|cap| *cap <= maximum).collect();
        allowed[allowed.len().saturating_sub(CAP_CHOICES)..].to_vec()
    }

    /// The steps plus the current value when it is not one of them, so the
    /// selected value is always one of the choices.
    fn choices(self, detailed: bool) -> Vec<usize> {
        let current = if detailed {
            self.current.detailed
        } else {
            self.current.normal
        };
        let mut choices = self.steps(detailed);
        if !choices.contains(&current) {
            choices.push(current);
            choices.sort_unstable();
        }
        choices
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
            // The account is the signed-in plan; its id means nothing to
            // the reader.
            Some(format!("OpenAI · ChatGPT · {}", plan.model_slug))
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

    pub fn style(&self) -> AnswerStyle {
        self.style
    }

    pub fn requests_per_minute(&self) -> usize {
        self.requests
    }

    /// Whether the selected connection can answer without a click at all.
    pub fn automatic_supported(&self) -> bool {
        self.automatic_supported
    }

    pub fn automatic(&self) -> bool {
        self.automatic
    }

    pub fn microphone(&self) -> bool {
        self.microphone
    }

    pub fn speculative(&self) -> bool {
        self.speculative
    }

    /// The model and recipient that receive meeting text, when one is selected.
    pub fn destination(&self) -> Option<&str> {
        self.destination.as_deref()
    }

    pub fn reasoning(&self) -> Option<XaiReasoningEffort> {
        self.reasoning
    }

    /// The effective normal and detailed answer lengths, when this connection
    /// lets Freely choose them.
    pub fn token_caps(&self) -> Option<(usize, usize)> {
        self.token_limits.map(TokenLimits::effective)
    }

    /// The answer lengths a form offers, capped by the selected provider.
    pub fn cap_choices(&self, detailed: bool) -> Vec<usize> {
        self.token_limits
            .map(|limits| limits.choices(detailed))
            .unwrap_or_default()
    }

    /// The plain name of an answer-length choice: Short, Medium, Long and
    /// Longest up the steps this connection offers. A saved value between
    /// the steps is named by its size instead.
    pub fn length_name(&self, cap: usize, detailed: bool, russian: bool) -> String {
        let steps = self
            .token_limits
            .map(|limits| limits.steps(detailed))
            .unwrap_or_default();
        match steps.iter().position(|step| *step == cap) {
            Some(index) => {
                let (en, ru) = LENGTH_NAMES[index];
                if russian { ru } else { en }.to_owned()
            }
            None => {
                let words = approximate_words(cap);
                if russian {
                    format!("Около {words} слов")
                } else {
                    format!("About {words} words")
                }
            }
        }
    }

    /// Whether a direct choice would change a shown value.
    pub fn allows_choice(&self, choice: Choice) -> bool {
        match choice {
            Choice::Style(style) => style != self.style,
            Choice::Reasoning(level) => self.reasoning.is_some_and(|current| current != level),
            Choice::NormalCap(cap) => {
                self.token_caps().is_some_and(|(normal, _)| normal != cap)
                    && self.cap_choices(false).contains(&cap)
            }
            Choice::DetailedCap(cap) => {
                self.token_caps()
                    .is_some_and(|(_, detailed)| detailed != cap)
                    && self.cap_choices(true).contains(&cap)
            }
        }
    }

    /// Apply a direct choice with the same compare-before-save rule as
    /// [`Options::apply`].
    pub fn choose(
        &self,
        choice: Choice,
        settings: &mut DesktopSettings,
    ) -> Result<(), PreferencesError> {
        if !self.allows_choice(choice) || *self != Self::new(settings) {
            return Err(PreferencesError::InvalidConfiguration);
        }
        let ai = &mut settings.preferences.ai;
        match choice {
            Choice::Style(style) => ai.answer_style = style,
            Choice::Reasoning(level) => ai.reasoning_effort = level,
            Choice::NormalCap(cap) => ai.normal_output_tokens = cap,
            Choice::DetailedCap(cap) => ai.detailed_output_tokens = cap,
        }
        Ok(())
    }

    /// The billing note for automatic answers, shown beside that switch.
    pub fn automatic_disclosure(&self, russian: bool) -> Option<&'static str> {
        (self.destination.is_some() && self.automatic_supported).then_some(if russian {
            "Freely отвечает сам, когда кто-то задаёт вопрос. Для этого он отправляет ИИ сказанное и ваши заметки, в том числе для итогов в фоне. Это может расходовать лимит плана или стоить денег."
        } else {
            "Freely answers by itself when someone asks a question. For that it sends the AI what was said and your notes, also for summaries in the background. This can use up your plan or cost money."
        })
    }

    /// The billing note for early requests, shown beside that switch.
    pub fn speculation_disclosure(&self, russian: bool) -> &'static str {
        match (self.speculative, russian) {
            (true, false) => "Experimental early requests are on. Partial meeting questions may be sent and billed before the speaker finishes.",
            (true, true) => "Ранние запросы включены. Это экспериментальная функция: часть вопроса может быть отправлена и оплачена до конца реплики.",
            (false, false) => "Early requests can send partial questions before the speaker finishes. Cancelled requests may still incur charges.",
            (false, true) => "Ранние запросы могут отправить часть вопроса до конца реплики. Даже отменённые запросы могут быть платными.",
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
        }
    }

    fn next_cap(&self, action: Action) -> Option<usize> {
        let limits = self.token_limits?;
        let (normal, detailed) = limits.effective();
        match action {
            Action::LowerNormal | Action::RaiseNormal => {
                step(normal, action == Action::RaiseNormal, limits.maximum.normal)
            }
            Action::LowerDetailed | Action::RaiseDetailed => step(
                detailed,
                action == Action::RaiseDetailed,
                limits.maximum.detailed,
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
            LowerRate => ai.requests_per_minute = next_rate(self.requests, false),
            RaiseRate => ai.requests_per_minute = next_rate(self.requests, true),
            EnableAutomatic | DisableMicrophone => settings.approve_automatic_answers(false)?,
            EnableMicrophone => settings.approve_automatic_answers(true)?,
            EnableSpeculation | DisableSpeculation => {
                settings.set_speculative_answers(action == EnableSpeculation)?
            }
            DisableAutomatic => settings.disable_automatic_answers(),
            LowerNormal | RaiseNormal => {
                ai.normal_output_tokens = self
                    .next_cap(action)
                    .ok_or(PreferencesError::InvalidConfiguration)?
            }
            LowerDetailed | RaiseDetailed => {
                ai.detailed_output_tokens = self
                    .next_cap(action)
                    .ok_or(PreferencesError::InvalidConfiguration)?
            }
        }
        Ok(())
    }

    pub fn summary(&self, russian: bool) -> String {
        // "Name: value" reads correctly for every style in both languages.
        let style = style_label(self.style, russian);
        let mut lines = vec![if russian {
            format!(
                "Со следующей встречи · Стиль ответа: {} · до {} запросов в минуту",
                style.to_lowercase(),
                self.requests
            )
        } else {
            format!(
                "From the next meeting · Style: {style} · up to {} requests per minute",
                self.requests
            )
        }];
        if let Some(limits) = self.token_limits {
            let (normal, detailed) = limits.effective();
            let (normal, detailed) = (about_words(normal, russian), about_words(detailed, russian));
            lines.push(if russian {
                format!("Для этого подключения · обычный ответ {normal}, подробный — {detailed}. Изменения применяются ко всем моделям с учётом их лимитов.")
            } else {
                format!("This connection · normal answers {normal}, detailed answers {detailed}. Changes apply across models, subject to their limits.")
            });
        }
        if let Some(reasoning) = self.reasoning {
            let level = reasoning_label(reasoning, russian);
            lines.push(if russian {
                format!("Рассуждения xAI: {}", level.to_lowercase())
            } else {
                format!("xAI reasoning: {level}")
            });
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
            if let Some(disclosure) = self.automatic_disclosure(russian) {
                lines.push(disclosure.into());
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
                lines.push(self.speculation_disclosure(russian).into());
            }
        }
        lines.join("\n")
    }
}

#[cfg(test)]
mod tests;
