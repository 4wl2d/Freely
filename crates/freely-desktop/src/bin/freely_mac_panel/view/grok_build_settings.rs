use super::PanelView;
use crate::view::{option, text};
use crate::Message;
use freely_mac_host::protocol::{
    GrokBuildSettingsCommand as Command, GrokBuildSettingsEvent as Event,
    GrokBuildSettingsFailure as Failure, MeetingLanguage, PanelEvent,
};
use freely_storage::{ApiAnswerSettings, CustomAnswerSettings, GrokBuildAnswerSettings};
use gpui::{div, prelude::*, rgb, Context, Div, ElementId, SharedString, Stateful};

#[derive(Clone)]
pub enum Action {
    Open,
    Close,
    SignIn(Option<GrokBuildAnswerSettings>),
    Catalog,
    Model(String),
    Acknowledge { model: String, accepted: bool },
    Verify(String),
    Disconnect(GrokBuildAnswerSettings),
}

pub(crate) enum Received {
    Ignored,
    Updated,
    Send(Box<PanelEvent>),
    Selected {
        retired_api_answer: Option<ApiAnswerSettings>,
        retired_custom_answer: Option<CustomAnswerSettings>,
    },
}

struct Pending {
    id: u64,
    command: Command,
    sign_in_after_disconnect: bool,
}

#[derive(Default)]
pub(crate) struct GrokBuildSettingsPanel {
    pub(crate) open: bool,
    selected: Option<GrokBuildAnswerSettings>,
    rejected: bool,
    sequence: u64,
    pending: Option<Pending>,
    models: Option<Vec<String>>,
    model: Option<String>,
    acknowledged: bool,
    failure: Option<Failure>,
    pub(crate) retirement_warning: bool,
}

impl GrokBuildSettingsPanel {
    pub(crate) fn new(selected: Option<GrokBuildAnswerSettings>) -> Self {
        Self {
            selected,
            ..Self::default()
        }
    }

    pub(crate) fn selected(&self) -> Option<&GrokBuildAnswerSettings> {
        self.selected.as_ref().filter(|_| !self.needs_reload())
    }

    pub(crate) fn reload(&self, saved: Option<GrokBuildAnswerSettings>) -> Self {
        Self {
            sequence: self.sequence,
            rejected: self.rejected() && self.selected == saved,
            ..Self::new(saved)
        }
    }

    pub(crate) fn clear_selected(&mut self) {
        self.selected = None;
        self.rejected = false;
    }

    pub(crate) fn rejected(&self) -> bool {
        self.selected.is_some() && self.rejected
    }

    pub(crate) fn reject_saved(&mut self) {
        self.rejected = self.selected.is_some();
    }

    pub(crate) fn needs_reload(&self) -> bool {
        matches!(
            self.failure,
            Some(Failure::SelectionChanged | Failure::ReloadRequired)
        )
    }

    fn saving(&self) -> bool {
        self.pending.as_ref().is_some_and(|pending| {
            matches!(
                pending.command,
                Command::Verify { .. } | Command::Disconnect { .. }
            )
        })
    }

    pub(crate) fn close(&mut self) -> bool {
        if !self.open {
            return false;
        }
        self.open = false;
        self.pending = None;
        self.clear_catalog();
        if !self.needs_reload() {
            self.failure = None;
        }
        true
    }

    fn clear_catalog(&mut self) {
        self.models = None;
        self.model = None;
        self.acknowledged = false;
    }

    pub(crate) fn action(&mut self, action: Action) -> Option<PanelEvent> {
        match action {
            Action::Open => {
                self.open = true;
                return None;
            }
            Action::Close if !self.saving() => {
                return self.close().then_some(PanelEvent::CloseGrokBuildSettings);
            }
            _ => {}
        }
        if !self.open || self.needs_reload() || self.pending.is_some() {
            return None;
        }
        let sign_in_after_disconnect = matches!(&action, Action::SignIn(Some(_)));
        let command = match action {
            Action::SignIn(expected) if self.selected() == expected.as_ref() => {
                self.clear_catalog();
                match expected {
                    Some(expected) => Command::Disconnect { expected },
                    None => Command::SignIn,
                }
            }
            Action::Catalog => {
                self.clear_catalog();
                Command::Catalog
            }
            Action::Model(model) => {
                if self
                    .models
                    .as_ref()
                    .is_some_and(|models| models.contains(&model))
                    && self.model.as_ref() != Some(&model)
                {
                    self.model = Some(model);
                    self.acknowledged = false;
                    self.failure = None;
                }
                return None;
            }
            Action::Acknowledge { model, accepted } if self.model.as_ref() == Some(&model) => {
                self.acknowledged = accepted;
                return None;
            }
            Action::Verify(model) if self.acknowledged && self.model.as_ref() == Some(&model) => {
                self.acknowledged = false;
                Command::Verify { model }
            }
            Action::Disconnect(expected) if self.selected() == Some(&expected) => {
                Command::Disconnect { expected }
            }
            _ => return None,
        };
        self.failure = None;
        self.sequence = self.sequence.checked_add(1)?;
        let id = self.sequence;
        self.pending = Some(Pending {
            id,
            command: command.clone(),
            sign_in_after_disconnect,
        });
        Some(PanelEvent::GrokBuildSettings {
            request_id: id,
            command,
        })
    }

    pub(crate) fn received(&mut self, request_id: u64, event: Event) -> Received {
        let Some(pending) = self.pending.take_if(|pending| pending.id == request_id) else {
            return Received::Ignored;
        };
        match (pending.command, event) {
            (Command::SignIn | Command::Catalog, Event::Catalog { models }) => {
                if let Some(saved) = &self.selected {
                    if !models.contains(&saved.model) {
                        self.failure = Some(Failure::ModelUnavailable);
                        self.rejected = true;
                    }
                }
                self.models = Some(models);
            }
            (
                Command::Verify { model },
                Event::Selected {
                    saved,
                    retired_api_answer,
                    retired_custom_answer,
                },
            ) if saved.model == model => {
                self.selected = Some(saved);
                self.rejected = false;
                self.model = None;
                return Received::Selected {
                    retired_api_answer,
                    retired_custom_answer,
                };
            }
            (Command::Disconnect { .. }, Event::Disconnected) => {
                self.clear_selected();
                self.clear_catalog();
                // Only the helper's durable disconnect receipt may begin the
                // replacement login. A failed login then leaves no active model.
                if pending.sign_in_after_disconnect {
                    if let Some(event) = self.action(Action::SignIn(None)) {
                        return Received::Send(Box::new(event));
                    }
                }
            }
            (command, Event::Failed(failure)) => {
                if matches!(
                    failure,
                    Failure::ModelUnavailable
                        | Failure::SignInRequired
                        | Failure::NotInstalled
                        | Failure::SignInFailed
                ) {
                    if let Some(saved) = &self.selected {
                        if !matches!(&command, Command::Verify { model }
                            if failure == Failure::ModelUnavailable && model != &saved.model)
                        {
                            self.rejected = true;
                        }
                    }
                    self.clear_catalog();
                }
                self.failure = Some(failure);
            }
            (Command::Verify { .. } | Command::Disconnect { .. }, _) => {
                self.failure = Some(Failure::ReloadRequired);
            }
            _ => self.failure = Some(Failure::Unavailable),
        }
        Received::Updated
    }
}

pub(crate) fn control(
    cx: &Context<PanelView>,
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
    action: Action,
) -> Stateful<Div> {
    option(id, label, selected).on_click(cx.listener(move |view, _, _, _| {
        let _ = view.send.send(Message::GrokBuildSettings(action.clone()));
    }))
}

pub(super) fn render(
    settings: &GrokBuildSettingsPanel,
    language: MeetingLanguage,
    cx: &Context<PanelView>,
) -> Div {
    let tr = |english, russian| text(language, english, russian);
    let button = |id, label, selected, action| control(cx, id, label, selected, action);
    let idle = settings.pending.is_none() && !settings.needs_reload();
    div()
        .flex().flex_col().flex_1().min_h_0().gap_3()
        .tab_group()
        .on_key_down(crate::view::navigate_tab)
        .child(div().id("grok-build-settings-content")
            .flex().flex_col().flex_1().min_h_0().gap_3().overflow_y_scroll()
            .child(tr(
                "The official Grok Build client manages a separate sign-in for Freely.",
                "Официальный клиент Grok Build управляет отдельным входом для Freely.",
            ))
            .when(settings.selected.is_none() && !settings.needs_reload(), |body| body.child(div().text_sm().child(tr(
                "No Grok Build model is enabled. Approve usage and verify a model to connect.",
                "Модель Grok Build не подключена. Подтвердите расход лимита и проверьте модель.",
            ))))
            .when_some(settings.selected(), |body, selected| {
                let label = if settings.rejected() {
                    tr("Verify again", "Проверьте снова")
                } else {
                    tr("Saved model", "Сохранённая модель")
                };
                body.child(format!("{label} · {}", selected.model))
                    .child(div().text_sm().child(tr(
                        "Signing in again disconnects this model first. Approve usage and verify a model to reconnect.",
                        "Повторный вход сначала отключит модель. Для подключения подтвердите расход лимита и проверьте модель.",
                    )))
            })
            .when_some(settings.pending.as_ref(), |body, pending| {
                body.child(match pending.command {
                    Command::SignIn => tr("Complete sign-in in the page opened by Grok Build.", "Завершите вход на странице, которую открыл Grok Build."),
                    Command::Catalog => tr("Loading models from Grok Build…", "Загружаем модели Grok Build…"),
                    Command::Verify { .. } => tr("Verifying and enabling the selected model…", "Проверяем и подключаем выбранную модель…"),
                    Command::Disconnect { .. } => tr("Disconnecting Grok Build from Freely…", "Отключаем Grok Build от Freely…"),
                })
            })
            .when_some(settings.failure.as_ref(), |body, failure| {
                body.child(div().text_sm().text_color(rgb(crate::appearance::colors().muted)).child(failure_label(failure, language)))
            })
            .when(settings.retirement_warning, |body| body.child(div().text_sm().child(tr(
                "The previous answer API key may still be stored in Keychain.",
                "Прежний ключ API ответов может оставаться в Связке ключей.",
            ))))
            .when(idle, |body| {
                body.child(div().flex().flex_wrap().gap_2()
                    .child(button("grok-build-catalog", tr("Load account models", "Загрузить модели аккаунта"), true, Action::Catalog))
                    .child(button("grok-build-sign-in", if settings.selected().is_some() {
                        tr("Disconnect and sign in again", "Отключить и войти снова")
                    } else {
                        tr("Sign in through Grok Build", "Войти через Grok Build")
                    }, false, Action::SignIn(settings.selected().cloned()))))
                    .when_some(settings.models.as_ref(), |body, models| {
                        if models.is_empty() {
                            body.child(tr("This account has no supported models.", "У этого аккаунта нет поддерживаемых моделей."))
                        } else {
                            body.child(tr("Models available to this account", "Модели, доступные аккаунту"))
                                .child(div().flex().flex_wrap().gap_2().children(models.iter().enumerate().map(|(index, model)| {
                                    control(cx, ("grok-build-model", index), model.clone(), settings.model.as_ref() == Some(model), Action::Model(model.clone()))
                                })))
                        }
                    })
                    .when_some(settings.model.as_ref(), |body, model| {
                        body.child(div().text_sm().child(tr(
                            "Verification sends a short test prompt. After enabling, Freely can send questions and meeting text to the selected model. Both use your Grok plan and may incur additional charges based on your account’s billing settings.",
                            "Проверка отправляет короткий тестовый запрос. После подключения Freely может отправлять выбранной модели вопросы и текст встречи. Эти запросы расходуют лимит плана Grok и могут повлечь дополнительные списания по настройкам оплаты аккаунта.",
                        )))
                        .child(button("grok-build-acknowledge", if settings.acknowledged {
                            tr("Plan usage and possible charges accepted", "Расход лимита и возможные списания подтверждены")
                        } else {
                            tr("Accept plan usage and possible charges", "Подтвердить расход лимита и возможные списания")
                        }, settings.acknowledged, Action::Acknowledge { model: model.clone(), accepted: !settings.acknowledged }))
                        .when(settings.acknowledged, |body| body.child(button(
                            "grok-build-verify", tr("Verify and enable", "Проверить и подключить"), true, Action::Verify(model.clone()),
                        )))
                    })
            }))
        .child(div().flex().flex_wrap().gap_2()
            .when_some(settings.selected().filter(|_| idle), |actions, saved| actions.child(button(
                "grok-build-disconnect", tr("Disconnect from Freely", "Отключить от Freely"), false, Action::Disconnect(saved.clone()),
            )))
            .when(!settings.saving(), |actions| {
                let signing_in = settings.pending.as_ref().is_some_and(|pending| matches!(pending.command, Command::SignIn));
                let label = if signing_in { tr("Cancel sign-in", "Отменить вход") } else { tr("Back", "Назад") };
                actions.child(button("grok-build-back", label, false, Action::Close))
            }))
}

fn failure_label(failure: &Failure, language: MeetingLanguage) -> &'static str {
    let tr = |english, russian| text(language, english, russian);
    match failure {
        Failure::NotInstalled => tr("Install the official Grok Build client and try again.", "Установите официальный клиент Grok Build и повторите попытку."),
        Failure::SignInRequired => tr("Sign in through Grok Build to load the account’s models.", "Войдите через Grok Build, чтобы загрузить модели аккаунта."),
        Failure::SignInFailed => tr("Grok Build could not complete sign-in.", "Grok Build не смог завершить вход."),
        Failure::SignInCancelled => tr("Sign-in was cancelled when Freely was hidden. Sign in again to continue.", "Вход отменён при скрытии Freely. Чтобы продолжить, войдите снова."),
        Failure::ModelUnavailable => tr("The selected model is unavailable to this account. Reload the model list.", "Выбранная модель недоступна этому аккаунту. Обновите список моделей."),
        Failure::IncompatibleRuntime => tr("Update the official Grok Build client and try again.", "Обновите официальный клиент Grok Build и повторите попытку."),
        Failure::TimedOut => tr("Grok Build did not respond in time. Try again.", "Grok Build не ответил вовремя. Повторите попытку."),
        Failure::VerificationFailed => tr("Grok Build could not complete the test. Check your account limits or choose another connection.", "Grok Build не смог завершить проверку. Проверьте лимиты аккаунта или выберите другое подключение."),
        Failure::SelectionChanged | Failure::ReloadRequired => tr("Hide and reopen Freely to review the saved answer connection.", "Скройте и снова откройте Freely, чтобы проверить сохранённое подключение."),
        Failure::Rejected => tr("Could not save the Grok Build connection.", "Не удалось сохранить подключение Grok Build."),
        Failure::Unavailable => tr("Grok Build is currently unavailable.", "Grok Build сейчас недоступен."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switching_logins_waits_for_disconnect_and_requires_fresh_usage_approval() {
        let saved = GrokBuildAnswerSettings {
            model: "grok-4.7".into(),
        };
        let mut panel = GrokBuildSettingsPanel::new(Some(saved.clone()));
        panel.action(Action::Open);
        panel.action(Action::Catalog);
        panel.received(panel.sequence, Event::Failed(Failure::SignInRequired));
        assert!(panel.rejected());
        assert_eq!(panel.selected(), Some(&saved));
        panel.action(Action::Close);
        let old_sequence = panel.sequence;
        panel = panel.reload(Some(saved.clone()));
        panel.action(Action::Open);
        assert!(matches!(panel.action(Action::SignIn(Some(saved.clone()))),
            Some(PanelEvent::GrokBuildSettings {command:Command::Disconnect {expected},..}) if expected==saved));
        assert!(panel.sequence > old_sequence);
        assert!(panel.rejected());
        let Received::Send(event) = panel.received(panel.sequence, Event::Disconnected) else {
            panic!("expected sign-in after durable disconnect")
        };
        assert!(matches!(
            *event,
            PanelEvent::GrokBuildSettings {
                command: Command::SignIn,
                ..
            }
        ));
        assert!(panel.selected().is_none());
        panel.received(
            panel.sequence,
            Event::Catalog {
                models: vec![saved.model.clone()],
            },
        );
        assert!(panel.selected().is_none());
        panel.action(Action::Model(saved.model.clone()));
        assert!(panel.action(Action::Verify(saved.model.clone())).is_none());
        panel.action(Action::Acknowledge {
            model: saved.model.clone(),
            accepted: true,
        });
        panel.action(Action::Verify(saved.model.clone())).unwrap();
        panel.received(
            panel.sequence,
            Event::Selected {
                saved,
                retired_api_answer: None,
                retired_custom_answer: None,
            },
        );
        assert!(!panel.rejected());
        assert!(panel.selected().is_some());
    }

    #[test]
    fn failed_disconnect_does_not_launch_login_and_cancellation_never_reactivates_a_model() {
        let saved = GrokBuildAnswerSettings {
            model: "grok-4.7".into(),
        };
        let mut panel = GrokBuildSettingsPanel::new(Some(saved.clone()));
        panel.action(Action::Open);
        panel.action(Action::SignIn(Some(saved.clone())));
        assert!(matches!(
            panel.received(panel.sequence, Event::Failed(Failure::Rejected)),
            Received::Updated
        ));
        assert_eq!(panel.selected(), Some(&saved));
        assert!(panel.pending.is_none());
        panel.action(Action::SignIn(Some(saved)));
        assert!(matches!(
            panel.received(panel.sequence, Event::Disconnected),
            Received::Send(_)
        ));
        assert!(matches!(
            panel.action(Action::Close),
            Some(PanelEvent::CloseGrokBuildSettings)
        ));
        panel.action(Action::Open);
        assert!(panel.selected().is_none());
        assert!(panel.models.is_none() && !panel.acknowledged);
    }

    #[test]
    fn delayed_disconnect_cannot_remove_the_replacement_model() {
        let mut panel = GrokBuildSettingsPanel::new(Some(GrokBuildAnswerSettings {
            model: "grok-4.6".into(),
        }));
        panel.action(Action::Open);
        let old_button = Action::Disconnect(panel.selected().unwrap().clone());
        let stale_login = Action::SignIn(panel.selected().cloned());
        panel.selected = Some(GrokBuildAnswerSettings {
            model: "grok-4.7".into(),
        });
        assert!(panel.action(old_button).is_none());
        assert!(panel.action(stale_login).is_none());
        assert!(panel.action(Action::SignIn(None)).is_none());
    }

    #[test]
    fn repeated_activation_of_the_same_billing_choice_is_idempotent() {
        let mut panel = GrokBuildSettingsPanel {
            open: true,
            model: Some("test-model".into()),
            ..Default::default()
        };
        let accept = Action::Acknowledge {
            model: "test-model".into(),
            accepted: true,
        };
        panel.action(accept.clone());
        panel.action(accept);
        assert!(panel.acknowledged);
    }

    #[test]
    fn billing_acknowledgement_applies_to_one_exact_model() {
        let first = "grok-4.7".to_owned();
        let second = "grok-4.6".to_owned();
        let mut panel = GrokBuildSettingsPanel {
            open: true,
            models: Some(vec![first.clone(), second.clone()]),
            ..GrokBuildSettingsPanel::default()
        };

        assert!(panel.action(Action::Model(first.clone())).is_none());
        assert!(panel
            .action(Action::Acknowledge {
                model: first.clone(),
                accepted: true
            })
            .is_none());
        assert!(panel.action(Action::Model(second.clone())).is_none());
        assert!(panel
            .action(Action::Acknowledge {
                model: first.clone(),
                accepted: true
            })
            .is_none());
        assert!(panel.action(Action::Verify(second.clone())).is_none());

        assert!(panel
            .action(Action::Acknowledge {
                model: second.clone(),
                accepted: true
            })
            .is_none());
        assert!(panel.action(Action::Verify(first)).is_none());
        assert!(matches!(
            panel.action(Action::Verify(second.clone())),
            Some(PanelEvent::GrokBuildSettings { command: Command::Verify { model }, .. }) if model == second
        ));
    }

    #[test]
    fn a_catalog_reply_from_before_close_cannot_restore_old_choices() {
        let mut panel = GrokBuildSettingsPanel::default();
        assert!(panel.action(Action::Open).is_none());
        let Some(PanelEvent::GrokBuildSettings { request_id, .. }) = panel.action(Action::Catalog)
        else {
            panic!("expected a catalog request");
        };
        assert!(matches!(
            panel.action(Action::Close),
            Some(PanelEvent::CloseGrokBuildSettings)
        ));
        assert!(panel.action(Action::Open).is_none());
        assert!(panel.action(Action::Catalog).is_some());
        assert!(matches!(
            panel.received(
                request_id,
                Event::Catalog {
                    models: vec!["grok-4.7".into()]
                }
            ),
            Received::Ignored
        ));
        assert!(panel.models.is_none());
    }
}
