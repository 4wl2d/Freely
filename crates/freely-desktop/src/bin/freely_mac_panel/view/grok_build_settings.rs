//! Answers through the Grok plan. The official Grok Build client owns the
//! sign-in, and Freely only asks it for models, a test and answers.
mod controls;

use super::api_answers::editor;
pub(crate) use controls::render;
use freely_mac_host::protocol::{
    GrokBuildSettingsCommand as Command, GrokBuildSettingsEvent as Event,
    GrokBuildSettingsFailure as Failure, PanelEvent,
};
use freely_storage::{ApiAnswerSettings, CustomAnswerSettings, GrokBuildAnswerSettings};
use gpui::ScrollHandle;

#[derive(Clone, PartialEq)]
pub enum Action {
    Open,
    Close,
    /// Undoes one step, and closes at the first one.
    Back,
    SignIn(Option<GrokBuildAnswerSettings>),
    Catalog,
    Model(String),
    Acknowledge {
        model: String,
        accepted: bool,
    },
    Verify(String),
    Disconnect(GrokBuildAnswerSettings),
    ConfirmDisconnect(GrokBuildAnswerSettings),
    /// Confirms "Disconnect and sign in again" for the model it named.
    ConfirmSignInAgain(GrokBuildAnswerSettings),
    CancelDisconnect,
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

/// The page of the editor. Each asks one thing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// Nothing is connected yet.
    Start,
    Browser,
    Models,
    /// The saved connection and what can change about it.
    Connection,
    Question,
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
    /// Where the list of models stands. What went wrong is said at its top.
    list: ScrollHandle,
    acknowledged: bool,
    failure: Option<Failure>,
    pub(crate) retirement_warning: bool,
    pub(crate) origin: editor::Origin,
    /// The disconnect question that is showing, if any.
    confirming: Option<Question>,
    /// The last test passed and saved its model.
    verified: bool,
    /// The saved connection is gone, and so is the reason to stay.
    left: bool,
}

/// A question before the saved model is removed.
#[derive(Clone, PartialEq)]
struct Question {
    saved: GrokBuildAnswerSettings,
    /// A new sign-in follows the disconnect.
    sign_in: bool,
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
            origin: self.origin,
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
        self.confirming = None;
        self.verified = false;
        self.left = false;
        self.clear_catalog();
        if !self.needs_reload() {
            self.failure = None;
        }
        true
    }

    fn step(&self) -> Step {
        match self.pending.as_ref().map(|pending| &pending.command) {
            Some(Command::SignIn) => Step::Browser,
            Some(Command::Disconnect { .. }) => Step::Question,
            _ if self.confirming.is_some() => Step::Question,
            _ if self.models.is_some() => Step::Models,
            // An unconfirmed save still shows what it is about.
            _ if self.selected.is_some() => Step::Connection,
            _ => Step::Start,
        }
    }

    /// The client answers, but nobody is signed in to it.
    fn needs_sign_in(&self) -> bool {
        matches!(
            self.failure,
            Some(Failure::SignInRequired | Failure::SignInFailed | Failure::SignInCancelled)
        )
    }

    /// Nothing is left to do or to read here.
    pub(crate) fn settled(&self) -> bool {
        self.open
            && !self.retirement_warning
            && self.failure.is_none()
            && (self.verified || self.left)
    }

    fn clear_catalog(&mut self) {
        self.models = None;
        self.model = None;
        self.acknowledged = false;
    }

    pub(crate) fn action(&mut self, action: Action) -> Option<PanelEvent> {
        let asking = self.confirming.is_some();
        // Any other step withdraws an open disconnect question.
        if !matches!(
            action,
            Action::Disconnect(_)
                | Action::ConfirmDisconnect(_)
                | Action::SignIn(Some(_))
                | Action::ConfirmSignInAgain(_)
        ) {
            self.confirming = None;
        }
        // The next step replaces the last test result.
        if !matches!(action, Action::Open) {
            self.verified = false;
            self.left = false;
        }
        match action {
            Action::Open => {
                self.open = true;
                return None;
            }
            Action::Close if !self.saving() => {
                return self.close().then_some(PanelEvent::CloseGrokBuildSettings);
            }
            Action::Back if !self.saving() => {
                if asking {
                    return None;
                }
                // A request that is on its way can only be dropped with the
                // editor.
                if self.pending.is_none() && self.step() == Step::Models {
                    self.clear_catalog();
                    self.failure = None;
                    return None;
                }
                return self.close().then_some(PanelEvent::CloseGrokBuildSettings);
            }
            _ => {}
        }
        if !self.open || self.needs_reload() || self.pending.is_some() {
            return None;
        }
        let sign_in_after_disconnect = matches!(&action, Action::ConfirmSignInAgain(_));
        let command = match action {
            // Signing in again removes the saved model first, so it asks.
            Action::SignIn(Some(saved)) => {
                self.ask(saved, true);
                return None;
            }
            Action::SignIn(None) if self.selected().is_none() => {
                self.clear_catalog();
                Command::SignIn
            }
            Action::ConfirmSignInAgain(expected) if self.confirms(&expected, true) => {
                self.clear_catalog();
                Command::Disconnect { expected }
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
                    self.show_consent();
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
            Action::Disconnect(saved) => {
                self.ask(saved, false);
                return None;
            }
            Action::ConfirmDisconnect(expected) if self.confirms(&expected, false) => {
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

    /// Asks before removing the saved model. A stale button asks nothing.
    fn ask(&mut self, saved: GrokBuildAnswerSettings, sign_in: bool) {
        self.confirming = Some(Question { saved, sign_in })
            .filter(|question| self.selected() == Some(&question.saved));
    }

    /// True once, when the visible question still names the saved model.
    fn confirms(&mut self, expected: &GrokBuildAnswerSettings, sign_in: bool) -> bool {
        self.confirming
            .take()
            .is_some_and(|question| question.sign_in == sign_in && &question.saved == expected)
            && self.selected() == Some(expected)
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
                // The saved model is the one to keep. Otherwise Grok Build
                // lists its default first.
                self.model = match &self.selected {
                    Some(saved) => Some(saved.model.clone()).filter(|id| models.contains(id)),
                    None => models.first().cloned(),
                };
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
                self.clear_catalog();
                self.verified = true;
                return Received::Selected {
                    retired_api_answer,
                    retired_custom_answer,
                };
            }
            (Command::Disconnect { .. }, Event::Disconnected) => {
                self.clear_selected();
                self.clear_catalog();
                self.left = !pending.sign_in_after_disconnect;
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
        // What went wrong stands first.
        if self.failure.is_some() {
            editor::to_top(&self.list);
        } else {
            self.show_consent();
        }
        Received::Updated
    }

    /// The box to tick stands last, so a long page moves to its end once a
    /// model is chosen. Otherwise the page would ask for a box nobody sees.
    fn show_consent(&self) {
        if self.model.is_some() {
            self.list.scroll_to_bottom();
        } else {
            editor::to_top(&self.list);
        }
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
        // Signing in again asks first, then disconnects the model it named.
        assert!(panel.action(Action::SignIn(Some(saved.clone()))).is_none());
        assert_eq!(panel.sequence, old_sequence);
        assert!(
            matches!(panel.action(Action::ConfirmSignInAgain(saved.clone())),
            Some(PanelEvent::GrokBuildSettings {command:Command::Disconnect {expected},..}) if expected==saved)
        );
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
        panel.action(Action::ConfirmSignInAgain(saved.clone()));
        assert!(matches!(
            panel.received(panel.sequence, Event::Failed(Failure::Rejected)),
            Received::Updated
        ));
        assert_eq!(panel.selected(), Some(&saved));
        assert!(panel.pending.is_none());
        panel.action(Action::SignIn(Some(saved.clone())));
        panel.action(Action::ConfirmSignInAgain(saved));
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
        let old_confirmation = Action::ConfirmSignInAgain(panel.selected().unwrap().clone());
        panel.action(stale_login.clone());
        panel.selected = Some(GrokBuildAnswerSettings {
            model: "grok-4.7".into(),
        });
        assert!(panel.action(old_confirmation).is_none());
        assert!(panel.action(old_button).is_none());
        assert!(panel.action(stale_login).is_none());
        assert!(panel.confirming.is_none());
        assert!(panel.action(Action::SignIn(None)).is_none());
    }

    #[test]
    fn disconnect_asks_first_and_only_removes_the_model_it_named() {
        let saved = GrokBuildAnswerSettings {
            model: "grok-4.6".into(),
        };
        let mut panel = GrokBuildSettingsPanel::new(Some(saved.clone()));
        panel.action(Action::Open);
        assert!(
            panel
                .action(Action::ConfirmDisconnect(saved.clone()))
                .is_none(),
            "nothing was asked"
        );
        assert!(panel.action(Action::Disconnect(saved.clone())).is_none());
        assert!(panel
            .confirming
            .as_ref()
            .is_some_and(|question| question.saved == saved && !question.sign_in));
        assert!(
            panel
                .action(Action::ConfirmSignInAgain(saved.clone()))
                .is_none(),
            "a plain disconnect question never starts a sign-in"
        );
        panel.action(Action::Disconnect(saved.clone()));
        assert!(panel.action(Action::CancelDisconnect).is_none());
        assert!(panel.confirming.is_none());
        panel.action(Action::Disconnect(saved.clone()));
        panel.selected = Some(GrokBuildAnswerSettings {
            model: "grok-4.7".into(),
        });
        assert!(
            panel
                .action(Action::ConfirmDisconnect(saved.clone()))
                .is_none(),
            "the question named the replaced model"
        );
        panel.selected = Some(saved.clone());
        panel.action(Action::Disconnect(saved.clone()));
        assert!(matches!(
            panel.action(Action::ConfirmDisconnect(saved.clone())),
            Some(PanelEvent::GrokBuildSettings {
                command: Command::Disconnect { expected },
                ..
            }) if expected == saved
        ));
    }

    #[test]
    fn a_passed_test_reports_until_the_next_step() {
        let model = "grok-4.7".to_owned();
        let mut panel = GrokBuildSettingsPanel {
            open: true,
            models: Some(vec![model.clone()]),
            ..GrokBuildSettingsPanel::default()
        };
        panel.action(Action::Model(model.clone()));
        panel.action(Action::Acknowledge {
            model: model.clone(),
            accepted: true,
        });
        panel.action(Action::Verify(model.clone())).unwrap();
        assert!(!panel.verified);
        panel.received(
            panel.sequence,
            Event::Selected {
                saved: GrokBuildAnswerSettings { model },
                retired_api_answer: None,
                retired_custom_answer: None,
            },
        );
        assert!(panel.verified);
        panel.action(Action::Catalog);
        assert!(!panel.verified, "a new step replaces the result");
    }

    #[test]
    fn the_first_listed_model_is_suggested_but_never_accepts_charges() {
        let listed = |saved: Option<&str>| {
            let mut panel =
                GrokBuildSettingsPanel::new(saved.map(|model| GrokBuildAnswerSettings {
                    model: model.into(),
                }));
            panel.action(Action::Open);
            let Some(PanelEvent::GrokBuildSettings { request_id, .. }) =
                panel.action(Action::Catalog)
            else {
                panic!("expected a catalog request");
            };
            panel.received(
                request_id,
                Event::Catalog {
                    models: vec!["grok-4.7".into(), "grok-4.7-mini".into()],
                },
            );
            panel
        };
        let panel = listed(None);
        assert_eq!(panel.model.as_deref(), Some("grok-4.7"));
        assert!(!panel.acknowledged);
        assert_eq!(
            listed(Some("grok-4.7-mini")).model.as_deref(),
            Some("grok-4.7-mini")
        );
        assert_eq!(listed(Some("gone")).model, None);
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
    fn a_failed_test_is_told_where_the_list_begins() {
        let model = "grok-4.7".to_owned();
        let mut panel = GrokBuildSettingsPanel {
            open: true,
            models: Some(vec![model.clone()]),
            model: Some(model.clone()),
            acknowledged: true,
            ..GrokBuildSettingsPanel::default()
        };
        let scrolled = gpui::point(gpui::px(0.), gpui::px(-80.));
        panel.list.set_offset(scrolled);
        let Some(PanelEvent::GrokBuildSettings { request_id, .. }) =
            panel.action(Action::Verify(model))
        else {
            panic!("expected a verification request");
        };
        // Nothing moves while the test runs, or for a reply to something else.
        panel.received(request_id + 1, Event::Failed(Failure::Unavailable));
        assert_eq!(panel.list.offset(), scrolled);
        panel.received(request_id, Event::Failed(Failure::Unavailable));
        assert_eq!(panel.list.offset(), gpui::Point::default());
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
    #[test]
    fn a_model_that_was_used_closes_the_editor_and_an_uncertain_save_does_not() {
        let saved = GrokBuildAnswerSettings {
            model: "grok-4.7".into(),
        };
        let mut panel = GrokBuildSettingsPanel::new(None);
        panel.action(Action::Open);
        assert_eq!(panel.step(), Step::Start);
        panel.action(Action::Catalog);
        panel.received(
            panel.sequence,
            Event::Catalog {
                models: vec![saved.model.clone()],
            },
        );
        assert_eq!(panel.step(), Step::Models);
        panel.action(Action::Model(saved.model.clone()));
        panel.action(Action::Acknowledge {
            model: saved.model.clone(),
            accepted: true,
        });
        panel.action(Action::Verify(saved.model.clone())).unwrap();
        assert!(!panel.settled());
        panel.received(
            panel.sequence,
            Event::Selected {
                saved: saved.clone(),
                retired_api_answer: None,
                retired_custom_answer: None,
            },
        );
        assert!(panel.settled());
        // A leftover key has to be read first, beside the new connection.
        panel.retirement_warning = true;
        assert!(!panel.settled());
        assert_eq!(panel.step(), Step::Connection);
        panel.retirement_warning = false;
        panel.failure = Some(Failure::ReloadRequired);
        assert!(!panel.settled());
        assert_eq!(panel.step(), Step::Connection, "it says what it is about");
        assert!(panel.selected().is_none(), "and offers nothing unconfirmed");
    }

    #[test]
    fn back_leads_from_the_models_to_the_connection_and_then_out() {
        let mut panel = GrokBuildSettingsPanel::new(Some(GrokBuildAnswerSettings {
            model: "grok-4.7".into(),
        }));
        panel.action(Action::Open);
        panel.models = Some(vec!["grok-4.7".into()]);
        assert_eq!(panel.step(), Step::Models);
        assert!(panel.action(Action::Back).is_none());
        assert_eq!(panel.step(), Step::Connection);
        assert!(panel.open);
        panel.action(Action::Back);
        assert!(!panel.open);
    }
}
