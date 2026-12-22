//! The Grok Build editor: what it knows, which page it shows, and the
//! commands of the official client. One step at a time, as on the Mac.
mod view;

#[cfg(test)]
pub(super) use view::disconnect_name;
pub(super) use view::render_marked;

use super::answer_setup::unused_key::UnusedKey;
use super::SetupWindow;
use freely_desktop::grok_build::{DesktopGrokBuild, DesktopGrokBuildError, VerifiedGrokBuildModel};
use freely_llm::{GrokBuildError, LlmError};
use gpui::{Context, ScrollHandle};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use tokio::task::AbortHandle;

/// A control of the editor. The pointer and UI Automation press the same
/// step, which names the model it was drawn for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Step {
    Back,
    Cancel,
    /// Sign in. With a saved model it asks first, because signing in again
    /// disconnects the model it names.
    SignIn {
        replaces: Option<String>,
    },
    LoadModels,
    Model(String),
    /// Set the usage and charges consent for the model under review.
    AcceptUsage {
        model: String,
        accept: bool,
    },
    Verify(String),
    /// Ask before disconnecting the saved model it names.
    AskDisconnect(String),
    ConfirmDisconnect(String),
    /// Disconnect the saved model it names and sign in again.
    ConfirmSignInAgain(String),
    KeepConnected,
    /// Delete the key that no connection uses any more.
    RemoveUnusedKey,
}

/// What a pressed step does after the editor checked it.
#[derive(Debug, PartialEq, Eq)]
enum Press {
    Close,
    /// Run the command; `run_grok_build_command` checks it once more.
    Run(Command),
    /// Disconnect the saved model it names; `disconnect_grok_build` checks
    /// it once more. With `sign_in`, a successful disconnect signs in again.
    Disconnect {
        model: String,
        sign_in: bool,
    },
    RemoveUnusedKey,
    /// Only the editor's own state changed.
    Redraw,
    /// The step was drawn for a model, question or consent no longer shown.
    Ignore,
}

#[derive(Default)]
pub(super) struct GrokBuildSettings {
    models: Option<Vec<String>>,
    candidate: Option<String>,
    /// Where the page of models is scrolled to.
    scroll: ScrollHandle,
    /// The page moves to the box to tick when it is drawn next.
    show_consent: Rc<Cell<bool>>,
    accepted_usage: bool,
    job: Option<Job>,
    error: Option<Failure>,
    /// The model is in use, but a key that nothing uses any more stayed.
    credential_cleanup_failed: bool,
    unused_key: Option<UnusedKey>,
    /// Opened from the list of ways to connect, so Back returns to it.
    from_ways: bool,
    /// The question that waits for a second, explicit confirmation.
    asked: Option<Asked>,
}

/// Why the saved model is about to go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Asked {
    Disconnect,
    SignInAgain,
}

/// The page on screen. Each asks one thing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Page {
    /// Nothing is connected yet.
    Start,
    Browser,
    Models,
    /// The saved connection and what can change about it.
    Connection,
    Question,
}

struct Job {
    token: Arc<()>,
    abort: AbortHandle,
    status: JobStatus,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.abort.abort();
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Command {
    SignIn,
    Catalog,
    Verify(String),
}

#[derive(Clone, Copy)]
enum JobStatus {
    SignIn,
    Catalog,
    Verify,
}

enum Effect {
    Catalog(Vec<String>),
    Verified(DesktopGrokBuild, Box<VerifiedGrokBuildModel>),
}

enum Failure {
    Desktop(DesktopGrokBuildError),
    Unavailable,
}

/// What a page says about a failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Trouble {
    NotInstalled,
    SignInRequired,
    SignInFailed,
    ModelUnavailable,
    Incompatible,
    TimedOut,
    VerificationFailed,
    Changed,
    Rejected,
    RequestFailed,
    Unavailable,
}

impl Trouble {
    /// The client answers, but nobody is signed in to it.
    fn signs_in(self) -> bool {
        matches!(self, Self::SignInRequired | Self::SignInFailed)
    }
}

fn trouble(failure: &Failure) -> Trouble {
    let Failure::Desktop(error) = failure else {
        return Trouble::Unavailable;
    };
    match error {
        DesktopGrokBuildError::Connection(error)
        | DesktopGrokBuildError::Response(LlmError::GrokBuild(error)) => match error {
            GrokBuildError::NotInstalled => Trouble::NotInstalled,
            GrokBuildError::SignInRequired => Trouble::SignInRequired,
            GrokBuildError::SignInFailed => Trouble::SignInFailed,
            GrokBuildError::ModelUnavailable => Trouble::ModelUnavailable,
            GrokBuildError::IncompatibleRuntime | GrokBuildError::InvalidResponse => {
                Trouble::Incompatible
            }
            GrokBuildError::TimedOut => Trouble::TimedOut,
            GrokBuildError::RequestFailed | GrokBuildError::OutputTooLarge => {
                Trouble::RequestFailed
            }
        },
        DesktopGrokBuildError::VerificationFailed => Trouble::VerificationFailed,
        DesktopGrokBuildError::SelectionChanged | DesktopGrokBuildError::ReloadRequired => {
            Trouble::Changed
        }
        DesktopGrokBuildError::Settings(_) => Trouble::Rejected,
        DesktopGrokBuildError::Response(_) => Trouble::Unavailable,
    }
}

impl GrokBuildSettings {
    /// The page on screen for `saved`, the model the saved settings name.
    fn shown(&self, saved: Option<&str>) -> Page {
        if matches!(
            self.job.as_ref().map(|job| job.status),
            Some(JobStatus::SignIn)
        ) {
            Page::Browser
        } else if self.asked.is_some() && saved.is_some() {
            Page::Question
        } else if self.models.is_some() {
            Page::Models
        } else if saved.is_some() {
            Page::Connection
        } else {
            Page::Start
        }
    }

    /// Opens a catalog at the saved model. Otherwise the client lists its
    /// own default first.
    fn show_models(&mut self, models: Vec<String>, saved: Option<&str>) {
        self.accepted_usage = false;
        self.candidate = match saved {
            Some(saved) => models.iter().find(|model| *model == saved).cloned(),
            None => models.first().cloned(),
        };
        if saved.is_some() && self.candidate.is_none() && !models.is_empty() {
            self.error = Some(Failure::Desktop(GrokBuildError::ModelUnavailable.into()));
        }
        self.models = Some(models);
        self.show_consent();
    }

    /// The box to tick stands last, so a long page moves to it once a model is
    /// chosen. Otherwise the page would ask for a box nobody sees.
    fn show_consent(&self) {
        match self.candidate {
            Some(_) => self.show_consent.set(true),
            None => self.scroll.set_offset(Default::default()),
        }
    }

    fn reviewing(&self, model: &str) -> bool {
        self.job.is_none()
            && self.candidate.as_deref() == Some(model)
            && self
                .models
                .as_ref()
                .is_some_and(|models| models.iter().any(|id| id == model))
    }

    fn failed(&mut self, error: Failure) {
        if matches!(&error, Failure::Desktop(cause) if cause.requires_reconnect()) {
            self.models = None;
            self.candidate = None;
        }
        self.accepted_usage = false;
        self.error = Some(error);
        // What went wrong stands first.
        self.scroll.set_offset(Default::default());
    }

    /// Checks a pressed step against what the editor shows now: `saved`, the
    /// model the saved settings name; the Disconnect question; and the model
    /// under review with its consent. A step drawn for anything else does
    /// nothing. The window runs the result.
    fn press(&mut self, step: Step, saved: Option<&str>) -> Press {
        let idle = self.job.is_none();
        match step {
            // Back undoes one step: a question, a request on its way, the
            // list of models, and then the editor itself.
            Step::Back => {
                if self.asked.take().is_some() {
                    return Press::Redraw;
                }
                if !idle {
                    self.job = None;
                    self.accepted_usage = false;
                    return Press::Redraw;
                }
                if self.models.take().is_some() {
                    self.candidate = None;
                    self.accepted_usage = false;
                    self.error = None;
                    return Press::Redraw;
                }
                Press::Close
            }
            // Dropping the job aborts the sign-in, catalog load or check.
            Step::Cancel => {
                if idle {
                    return Press::Ignore;
                }
                self.job = None;
                self.accepted_usage = false;
                Press::Redraw
            }
            Step::SignIn { replaces } => {
                if !idle || self.asked.is_some() || replaces.as_deref() != saved {
                    return Press::Ignore;
                }
                if replaces.is_none() {
                    return Press::Run(Command::SignIn);
                }
                self.asked = Some(Asked::SignInAgain);
                Press::Redraw
            }
            Step::LoadModels if idle => Press::Run(Command::Catalog),
            Step::Model(model) => {
                if !idle
                    || !self
                        .models
                        .as_ref()
                        .is_some_and(|models| models.contains(&model))
                {
                    return Press::Ignore;
                }
                self.candidate = Some(model);
                self.accepted_usage = false;
                self.error = None;
                self.asked = None;
                self.show_consent();
                Press::Redraw
            }
            Step::AcceptUsage { model, accept } => {
                if !self.reviewing(&model) || self.accepted_usage == accept {
                    return Press::Ignore;
                }
                self.accepted_usage = accept;
                Press::Redraw
            }
            Step::Verify(model) if self.accepted_usage && self.reviewing(&model) => {
                Press::Run(Command::Verify(model))
            }
            Step::AskDisconnect(model) => {
                if !idle || self.asked.is_some() || saved != Some(model.as_str()) {
                    return Press::Ignore;
                }
                self.asked = Some(Asked::Disconnect);
                Press::Redraw
            }
            Step::ConfirmDisconnect(model) => self.confirms(Asked::Disconnect, model, saved),
            Step::ConfirmSignInAgain(model) => self.confirms(Asked::SignInAgain, model, saved),
            Step::KeepConnected if self.asked.is_some() => {
                self.asked = None;
                Press::Redraw
            }
            Step::RemoveUnusedKey if idle => Press::RemoveUnusedKey,
            Step::LoadModels | Step::Verify(_) | Step::KeepConnected | Step::RemoveUnusedKey => {
                Press::Ignore
            }
        }
    }

    /// Answers the visible question once, for the saved model it names.
    fn confirms(&mut self, asked: Asked, model: String, saved: Option<&str>) -> Press {
        if self.job.is_some() || self.asked != Some(asked) || saved != Some(model.as_str()) {
            return Press::Ignore;
        }
        self.asked = None;
        Press::Disconnect {
            model,
            sign_in: asked == Asked::SignInAgain,
        }
    }
}

impl SetupWindow {
    pub(super) fn open_grok_build_settings(&mut self, cx: &mut Context<Self>) {
        if self.display_ui_hidden()
            || self.grok_build_settings.is_some()
            || self.chatgpt_settings.is_some()
            || self.speech_setup.is_some()
            || self.speech_consent.is_some()
            || self.pending_plan_start.is_some()
            || !self
                .desktop
                .as_ref()
                .is_some_and(|desktop| desktop.is_idle())
        {
            return;
        }
        self.grok_build_settings = Some(GrokBuildSettings {
            from_ways: self.answer_setup.take().is_some(),
            ..Default::default()
        });
        cx.notify();
    }

    pub(super) fn close_grok_build_settings(&mut self, cx: &mut Context<Self>) {
        if self.grok_build_settings.take().is_some() {
            cx.notify();
        }
    }

    /// Leaves the editor for the page it was opened from.
    fn leave_grok_build_settings(&mut self, cx: &mut Context<Self>) {
        let ways = self
            .grok_build_settings
            .as_ref()
            .is_some_and(|editor| editor.from_ways);
        self.close_grok_build_settings(cx);
        if ways && !self.display_ui_hidden() {
            self.open_answers(cx);
        }
    }

    fn run_grok_build_command(&mut self, command: Command, cx: &mut Context<Self>) {
        if self.display_ui_hidden() {
            return;
        }
        let Some(editor) = self
            .grok_build_settings
            .as_mut()
            .filter(|editor| editor.job.is_none())
        else {
            return;
        };
        let Some(desktop) = self.desktop.as_ref().filter(|desktop| desktop.is_idle()) else {
            return;
        };
        if matches!(command, Command::SignIn) && desktop.settings.grok_build_answer.is_some() {
            return;
        }
        if let Command::Verify(model) = &command {
            if !editor.accepted_usage || !editor.reviewing(model) {
                return;
            }
        }
        let Some(directory) = desktop
            .settings_store
            .file_path()
            .parent()
            .map(ToOwned::to_owned)
        else {
            editor.error = Some(Failure::Unavailable);
            cx.notify();
            return;
        };
        editor.error = None;
        editor.credential_cleanup_failed = false;
        editor.unused_key = None;
        editor.accepted_usage = false;
        // A new job answers any pending question with Keep.
        editor.asked = None;
        let status = match &command {
            Command::SignIn => JobStatus::SignIn,
            Command::Catalog => JobStatus::Catalog,
            Command::Verify(_) => JobStatus::Verify,
        };
        if !matches!(status, JobStatus::Verify) {
            editor.models = None;
            editor.candidate = None;
        }
        let job = desktop.runtime.spawn(async move {
            let client = DesktopGrokBuild::installed(directory)?;
            match command {
                Command::SignIn => Ok(Effect::Catalog(client.sign_in().await?)),
                Command::Catalog => Ok(Effect::Catalog(client.models().await?)),
                Command::Verify(model) => {
                    let proof = client.verify_model(&model).await?;
                    Ok(Effect::Verified(client, Box::new(proof)))
                }
            }
        });
        let token = Arc::new(());
        editor.job = Some(Job {
            token: token.clone(),
            abort: job.abort_handle(),
            status,
        });
        cx.spawn(async move |this, cx| {
            let result = job.await.map_err(|_| Failure::Unavailable).and_then(
                |result: Result<Effect, DesktopGrokBuildError>| result.map_err(Failure::Desktop),
            );
            let _ = this.update(cx, |this, cx| {
                if this.display_ui_hidden() {
                    this.close_grok_build_settings(cx);
                    return;
                }
                let Some(editor) = this.grok_build_settings.as_mut().filter(|editor| {
                    editor
                        .job
                        .as_ref()
                        .is_some_and(|job| Arc::ptr_eq(&job.token, &token))
                }) else {
                    return;
                };
                editor.job = None;
                match result {
                    Ok(Effect::Catalog(models)) => {
                        let mut saved = None;
                        if let Some(desktop) = this.desktop.as_mut() {
                            saved = desktop
                                .settings
                                .grok_build_answer
                                .as_ref()
                                .map(|saved| saved.model.clone());
                            if saved.as_ref().is_some_and(|saved| !models.contains(saved)) {
                                desktop.reject_answers();
                            }
                        }
                        editor.show_models(models, saved.as_deref());
                    }
                    Ok(Effect::Verified(client, proof)) => {
                        let Some(desktop) =
                            this.desktop.as_mut().filter(|desktop| desktop.is_idle())
                        else {
                            return;
                        };
                        match client.commit_verified_model(*proof) {
                            Ok(committed) => {
                                desktop.settings = committed.settings;
                                desktop.confirm_answers();
                                editor.models = None;
                                editor.candidate = None;
                                editor.unused_key = UnusedKey::after_answers(
                                    &desktop.settings_store,
                                    committed.retired_api,
                                    committed.retired_custom,
                                );
                                editor.credential_cleanup_failed = editor.unused_key.is_some();
                                // The connection works, so nothing is left
                                // to ask. What could not be cleaned up is
                                // said on its page.
                                if !editor.credential_cleanup_failed {
                                    this.close_grok_build_settings(cx);
                                    return;
                                }
                            }
                            Err(error) => {
                                editor.error = Some(Failure::Desktop(error));
                                if let Ok(settings) = desktop.settings_store.read_existing() {
                                    desktop.settings = settings;
                                }
                            }
                        }
                    }
                    Err(error) => {
                        if let (Some(desktop), Failure::Desktop(cause)) =
                            (&mut this.desktop, &error)
                        {
                            let unavailable = matches!(
                                cause,
                                DesktopGrokBuildError::Connection(GrokBuildError::ModelUnavailable)
                                    | DesktopGrokBuildError::Response(LlmError::GrokBuild(
                                        GrokBuildError::ModelUnavailable
                                    ))
                            );
                            if cause.requires_reconnect()
                                && desktop.settings.grok_build_answer.as_ref().is_some_and(
                                    |saved| {
                                        !unavailable
                                            || editor.candidate.as_ref() == Some(&saved.model)
                                    },
                                )
                            {
                                desktop.reject_answers();
                            }
                        }
                        editor.failed(error);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn disconnect_grok_build(&mut self, reviewed_model: &str, cx: &mut Context<Self>) -> bool {
        if self.display_ui_hidden() {
            return false;
        }
        let Some(editor) = self
            .grok_build_settings
            .as_mut()
            .filter(|editor| editor.job.is_none())
        else {
            return false;
        };
        let Some(desktop) = self.desktop.as_mut().filter(|desktop| desktop.is_idle()) else {
            return false;
        };
        let Some(saved) = desktop
            .settings
            .grok_build_answer
            .as_ref()
            .filter(|saved| saved.model == reviewed_model)
        else {
            return false;
        };
        let disconnected = match DesktopGrokBuild::disconnect_saved(&desktop.settings_store, saved)
        {
            Ok(settings) => {
                desktop.settings = settings;
                desktop.confirm_answers();
                // Back still returns to where the editor was opened.
                *editor = GrokBuildSettings {
                    from_ways: editor.from_ways,
                    ..GrokBuildSettings::default()
                };
                true
            }
            Err(error) => {
                editor.error = Some(Failure::Desktop(error));
                if let Ok(settings) = desktop.settings_store.read_existing() {
                    desktop.settings = settings;
                }
                false
            }
        };
        cx.notify();
        disconnected
    }
}

impl SetupWindow {
    /// Press an editor control. `GrokBuildSettings::press` checks the step
    /// against what the editor shows now, so a press drawn for another
    /// saved model, question, model under review or consent does nothing.
    pub(super) fn grok_build_step(&mut self, step: Step, cx: &mut Context<Self>) {
        // Nothing is drawn while the display UI is hidden, so only leaving
        // the editor or stopping its work still acts.
        if self.display_ui_hidden() && !matches!(step, Step::Back | Step::Cancel) {
            return;
        }
        let saved = self
            .desktop
            .as_ref()
            .and_then(|desktop| desktop.settings.grok_build_answer.as_ref())
            .map(|saved| saved.model.as_str());
        let Some(editor) = self.grok_build_settings.as_mut() else {
            return;
        };
        match editor.press(step, saved) {
            Press::Close => self.leave_grok_build_settings(cx),
            Press::Run(command) => self.run_grok_build_command(command, cx),
            Press::Disconnect { model, sign_in } => {
                if !self.disconnect_grok_build(&model, cx) {
                    return;
                }
                if sign_in {
                    self.run_grok_build_command(Command::SignIn, cx);
                } else {
                    // The connection is gone, and so is the reason to stay.
                    self.close_grok_build_settings(cx);
                }
            }
            Press::RemoveUnusedKey => {
                let desktop = self.desktop.as_ref().filter(|desktop| desktop.is_idle());
                if let Some((desktop, key)) = desktop.zip(editor.unused_key.as_mut()) {
                    key.remove(&desktop.settings_store);
                    cx.notify();
                }
            }
            Press::Redraw => cx.notify(),
            Press::Ignore => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejected_model_requires_fresh_catalog_and_usage_consent() {
        let mut editor = GrokBuildSettings {
            models: Some(vec!["grok-4.6".into(), "grok-4.7".into()]),
            candidate: Some("grok-4.7".into()),
            accepted_usage: true,
            ..Default::default()
        };
        assert!(!editor.reviewing("grok-4.6"));
        assert!(editor.reviewing("grok-4.7"));
        editor.failed(Failure::Desktop(GrokBuildError::SignInRequired.into()));
        assert!(!editor.reviewing("grok-4.7"));
        assert!(!editor.accepted_usage && editor.models.is_none());
    }

    #[test]
    fn steps_act_only_on_the_saved_model_question_and_review_they_were_drawn_for() {
        let saved = Some("grok-4.6");
        let model = |id: &str| id.to_owned();
        let accept = |id: &str, accept| Step::AcceptUsage {
            model: model(id),
            accept,
        };
        let mut editor = GrokBuildSettings::default();
        assert_eq!(editor.press(Step::Back, saved), Press::Close);
        // Nothing runs, so there is nothing to cancel.
        assert_eq!(editor.press(Step::Cancel, saved), Press::Ignore);

        // Sign in names the saved model it replaces, or none.
        assert_eq!(
            editor.press(Step::SignIn { replaces: None }, None),
            Press::Run(Command::SignIn)
        );
        assert_eq!(
            editor.press(Step::SignIn { replaces: None }, saved),
            Press::Ignore
        );
        // Signing in again removes the saved model first, so it asks.
        let again = Step::SignIn {
            replaces: Some(model("grok-4.6")),
        };
        assert_eq!(editor.press(again.clone(), saved), Press::Redraw);
        assert_eq!(editor.shown(saved), Page::Question);
        assert_eq!(editor.press(again.clone(), saved), Press::Ignore);
        assert_eq!(
            editor.press(Step::ConfirmDisconnect(model("grok-4.6")), saved),
            Press::Ignore
        );
        assert_eq!(
            editor.press(Step::ConfirmSignInAgain(model("grok-4.5")), saved),
            Press::Ignore
        );
        assert_eq!(
            editor.press(Step::ConfirmSignInAgain(model("grok-4.6")), saved),
            Press::Disconnect {
                model: model("grok-4.6"),
                sign_in: true
            }
        );
        assert_eq!(
            editor.press(Step::ConfirmSignInAgain(model("grok-4.6")), saved),
            Press::Ignore
        );
        // Back withdraws the question and nothing else.
        assert_eq!(editor.press(again, saved), Press::Redraw);
        assert_eq!(editor.press(Step::Back, saved), Press::Redraw);
        assert_eq!(editor.shown(saved), Page::Connection);
        assert_eq!(
            editor.press(
                Step::SignIn {
                    replaces: Some(model("grok-4.5"))
                },
                saved
            ),
            Press::Ignore
        );
        assert_eq!(
            editor.press(Step::LoadModels, saved),
            Press::Run(Command::Catalog)
        );

        // A model is chosen only from the loaded catalog.
        assert_eq!(
            editor.press(Step::Model(model("grok-4.7")), saved),
            Press::Ignore
        );
        editor.models = Some(vec![model("grok-4.6"), model("grok-4.7")]);
        assert_eq!(
            editor.press(Step::Model(model("grok-5")), saved),
            Press::Ignore
        );
        assert_eq!(editor.candidate, None);
        assert_eq!(
            editor.press(Step::Model(model("grok-4.7")), saved),
            Press::Redraw
        );
        assert_eq!(editor.candidate.as_deref(), Some("grok-4.7"));

        // The consent and the check belong to the model under review.
        assert_eq!(
            editor.press(Step::Verify(model("grok-4.7")), saved),
            Press::Ignore
        );
        assert_eq!(editor.press(accept("grok-4.6", true), saved), Press::Ignore);
        assert!(!editor.accepted_usage);
        assert_eq!(editor.press(accept("grok-4.7", true), saved), Press::Redraw);
        assert!(editor.accepted_usage);
        // A repeated tick finds the consent already given.
        assert_eq!(editor.press(accept("grok-4.7", true), saved), Press::Ignore);
        assert_eq!(
            editor.press(Step::Verify(model("grok-4.6")), saved),
            Press::Ignore
        );
        assert_eq!(
            editor.press(Step::Verify(model("grok-4.7")), saved),
            Press::Run(Command::Verify(model("grok-4.7")))
        );
        // Choosing another model withdraws the consent.
        assert_eq!(
            editor.press(Step::Model(model("grok-4.6")), saved),
            Press::Redraw
        );
        assert!(!editor.accepted_usage);

        // Disconnect asks only for the saved model shown, and only its
        // question can be answered.
        assert_eq!(editor.press(Step::KeepConnected, saved), Press::Ignore);
        assert_eq!(
            editor.press(Step::ConfirmDisconnect(model("grok-4.6")), saved),
            Press::Ignore
        );
        assert_eq!(
            editor.press(Step::AskDisconnect(model("grok-4.5")), saved),
            Press::Ignore
        );
        assert_eq!(editor.asked, None);
        assert_eq!(
            editor.press(Step::AskDisconnect(model("grok-4.6")), saved),
            Press::Redraw
        );
        assert_eq!(editor.asked, Some(Asked::Disconnect));
        assert_eq!(
            editor.press(Step::ConfirmDisconnect(model("grok-4.5")), saved),
            Press::Ignore
        );
        assert_eq!(editor.asked, Some(Asked::Disconnect));
        assert_eq!(editor.press(Step::KeepConnected, saved), Press::Redraw);
        assert_eq!(editor.asked, None);
        editor.press(Step::AskDisconnect(model("grok-4.6")), saved);
        assert_eq!(
            editor.press(Step::ConfirmDisconnect(model("grok-4.6")), saved),
            Press::Disconnect {
                model: model("grok-4.6"),
                sign_in: false
            }
        );
        assert_eq!(editor.asked, None);
        // A second press of the same answer finds no question.
        assert_eq!(
            editor.press(Step::ConfirmDisconnect(model("grok-4.6")), saved),
            Press::Ignore
        );
        // Once nothing is saved, the question never opens for the old model.
        assert_eq!(
            editor.press(Step::AskDisconnect(model("grok-4.6")), None),
            Press::Ignore
        );

        // While an operation runs, only Back and Cancel act; Cancel stops it.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let task = runtime.spawn(std::future::pending::<()>());
        editor.job = Some(Job {
            token: Arc::new(()),
            abort: task.abort_handle(),
            status: JobStatus::Catalog,
        });
        for busy in [
            Step::LoadModels,
            Step::SignIn {
                replaces: Some(model("grok-4.6")),
            },
            Step::Model(model("grok-4.7")),
            accept("grok-4.6", true),
            Step::Verify(model("grok-4.6")),
            Step::AskDisconnect(model("grok-4.6")),
        ] {
            assert_eq!(editor.press(busy, saved), Press::Ignore);
        }
        assert!(editor.asked.is_none() && !editor.accepted_usage);
        assert_eq!(editor.candidate.as_deref(), Some("grok-4.6"));
        assert_eq!(editor.press(Step::Cancel, saved), Press::Redraw);
        assert!(editor.job.is_none());
        assert_eq!(editor.press(Step::Cancel, saved), Press::Ignore);
    }

    #[test]
    fn back_undoes_one_step_and_a_catalog_opens_at_its_own_model() {
        let models = || vec!["grok-4.7".to_owned(), "grok-4.6".to_owned()];
        let mut editor = GrokBuildSettings::default();
        assert_eq!(editor.shown(None), Page::Start);
        assert_eq!(editor.shown(Some("grok-4.6")), Page::Connection);

        // Without a saved model the client's own default is suggested, and
        // its use still has to be accepted.
        editor.show_models(models(), None);
        assert_eq!(editor.shown(None), Page::Models);
        assert_eq!(editor.candidate.as_deref(), Some("grok-4.7"));
        assert!(!editor.accepted_usage && editor.error.is_none());
        editor.show_models(models(), Some("grok-4.6"));
        assert_eq!(editor.candidate.as_deref(), Some("grok-4.6"));
        // A saved model that is gone leaves the choice open and says so.
        editor.show_models(models(), Some("grok-4.5"));
        assert_eq!(editor.candidate, None);
        assert_eq!(
            editor.error.as_ref().map(trouble),
            Some(Trouble::ModelUnavailable)
        );

        // A request on its way goes first, then the list, then the editor.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let task = runtime.spawn(std::future::pending::<()>());
        editor.job = Some(Job {
            token: Arc::new(()),
            abort: task.abort_handle(),
            status: JobStatus::Verify,
        });
        assert_eq!(editor.press(Step::Back, None), Press::Redraw);
        assert!(editor.job.is_none());
        assert_eq!(editor.shown(None), Page::Models);
        assert_eq!(editor.press(Step::Back, None), Press::Redraw);
        assert!(editor.error.is_none() && editor.candidate.is_none());
        assert_eq!(editor.press(Step::Back, None), Press::Close);

        // While the client signs in, the page is the browser's.
        editor.job = Some(Job {
            token: Arc::new(()),
            abort: task.abort_handle(),
            status: JobStatus::SignIn,
        });
        assert_eq!(editor.shown(None), Page::Browser);
    }
}
