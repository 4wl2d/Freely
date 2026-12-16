use super::answer_setup::retire_displaced_credentials;
use super::view::Style;
use super::{Desktop, SetupWindow};
use freely_desktop::grok_build::{DesktopGrokBuild, DesktopGrokBuildError, VerifiedGrokBuildModel};
use freely_llm::{GrokBuildError, LlmError};
use gpui::{div, prelude::*, Context, Div, FontWeight};
use std::sync::Arc;
use tokio::task::AbortHandle;

#[derive(Default)]
pub(super) struct GrokBuildSettings {
    models: Option<Vec<String>>,
    candidate: Option<String>,
    accepted_usage: bool,
    job: Option<Job>,
    error: Option<Failure>,
    credential_cleanup_failed: bool,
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

impl GrokBuildSettings {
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
        self.answer_setup = None;
        self.grok_build_settings = Some(GrokBuildSettings::default());
        cx.notify();
    }

    pub(super) fn close_grok_build_settings(&mut self, cx: &mut Context<Self>) {
        if self.grok_build_settings.take().is_some() {
            cx.notify();
        }
    }

    fn cancel_grok_build_job(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.grok_build_settings.as_mut() {
            editor.job = None;
            editor.accepted_usage = false;
            cx.notify();
        }
    }

    fn choose_grok_build_model(&mut self, choice: &str, cx: &mut Context<Self>) {
        if self.display_ui_hidden() {
            return;
        }
        if let Some(editor) = self.grok_build_settings.as_mut().filter(|editor| {
            editor.job.is_none()
                && editor
                    .models
                    .as_ref()
                    .is_some_and(|models| models.iter().any(|model| model == choice))
        }) {
            editor.candidate = Some(choice.to_owned());
            editor.accepted_usage = false;
            editor.error = None;
            cx.notify();
        }
    }

    fn set_grok_build_usage(&mut self, model: &str, accepted: bool, cx: &mut Context<Self>) {
        if self.display_ui_hidden() {
            return;
        }
        if let Some(editor) = self
            .grok_build_settings
            .as_mut()
            .filter(|editor| editor.reviewing(model))
        {
            editor.accepted_usage = accepted;
            cx.notify();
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
        editor.accepted_usage = false;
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
                        if let Some(desktop) = this.desktop.as_mut() {
                            if desktop
                                .settings
                                .grok_build_answer
                                .as_ref()
                                .is_some_and(|saved| !models.contains(&saved.model))
                            {
                                desktop.reject_answers();
                            }
                        }
                        editor.models = Some(models);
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
                                editor.candidate = None;
                                editor.credential_cleanup_failed = retire_displaced_credentials(
                                    &desktop.settings_store,
                                    committed.retired_api,
                                    committed.retired_custom,
                                )
                                .is_err();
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
                *editor = GrokBuildSettings::default();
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

pub(super) fn render(
    desktop: &Desktop,
    editor: &GrokBuildSettings,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let card = style.card()
        .child(div().text_xl().font_weight(FontWeight::SEMIBOLD).child("Grok Build"))
        .child(style.control(cx, "grok-build-back", style.t("Back to preparation", "К подготовке встречи"), false, SetupWindow::close_grok_build_settings))
        .child(style.muted(style.t(
            "The official Grok Build client manages a separate sign-in for Freely.",
            "Официальный клиент Grok Build управляет отдельным входом для Freely.",
        )))
        .when(desktop.settings.grok_build_answer.is_none(), |card| card.child(style.muted(style.t(
            "No Grok Build model is enabled. Approve usage and verify a model to connect.",
            "Модель Grok Build не подключена. Подтвердите расход лимита и проверьте модель.",
        ))))
        .when_some(desktop.settings.grok_build_answer.as_ref(), |card, saved| {
            let reviewed_model = saved.model.clone();
            let label = if desktop.answers_rejected() {
                style.t("Verify again", "Проверьте снова")
            } else {
                style.t("Saved model", "Сохранённая модель")
            };
            card.child(style.muted(format!("{label} · {}", saved.model)))
                .child(style.muted(style.t(
                    "Signing in again disconnects this model first. Approve usage and verify a model to reconnect.",
                    "Повторный вход сначала отключит модель. Для подключения подтвердите расход лимита и проверьте модель.",
                )))
                .when(editor.job.is_none(), |card| card.child(style.control(
                    cx, "grok-build-disconnect",
                    style.t("Disconnect in Freely", "Отключить в Freely"),
                    false, move |view, cx| { view.disconnect_grok_build(&reviewed_model, cx); },
                )))
        })
        .when_some(editor.error.as_ref(), |card, error| card.child(style.muted(error_text(error, style))))
        .when(editor.credential_cleanup_failed, |card| card.child(style.muted(style.t(
            "Grok Build is selected. Freely could not remove the previous API key from Windows Credential Manager.",
            "Выбран Grok Build. Freely не смог удалить прежний ключ API из диспетчера учётных данных Windows.",
        ))));
    if let Some(job) = &editor.job {
        let status = match job.status {
            JobStatus::SignIn => style.t(
                "Waiting for the Grok Build browser sign-in…",
                "Ждём завершения входа в Grok Build через браузер…",
            ),
            JobStatus::Catalog => style.t(
                "Loading models for the current Grok Build account…",
                "Загружаем модели текущего аккаунта Grok Build…",
            ),
            JobStatus::Verify => style.t(
                "Testing the selected Grok Build model…",
                "Проверяем выбранную модель Grok Build…",
            ),
        };
        return card.child(style.muted(status)).child(style.control(
            cx,
            "grok-build-cancel",
            style.t("Cancel", "Отмена"),
            false,
            SetupWindow::cancel_grok_build_job,
        ));
    }
    let previous = desktop
        .settings
        .grok_build_answer
        .as_ref()
        .map(|saved| saved.model.clone());
    card.child(
        div().flex().flex_wrap().gap_2()
            .child(style.control(
                cx, "grok-build-sign-in", if previous.is_some() {
                    style.t("Disconnect and sign in again", "Отключить и войти снова")
                } else {
                    style.t("Sign in to Grok Build", "Войти в Grok Build")
                }, false,
                move |view, cx| {
                    if previous.as_deref().is_none_or(|model| view.disconnect_grok_build(model, cx)) {
                        view.run_grok_build_command(Command::SignIn, cx);
                    }
                },
            ))
            .child(style.control(
                cx, "grok-build-catalog", style.t("Load account models", "Загрузить модели аккаунта"), false,
                |view, cx| view.run_grok_build_command(Command::Catalog, cx),
            )),
    )
    .when_some(editor.models.as_ref(), |card, models| {
        card.when(models.is_empty(), |card| card.child(style.muted(style.t(
            "This account offers no supported Grok Build models.",
            "В этом аккаунте нет поддерживаемых моделей Grok Build.",
        ))))
        .children(models.iter().enumerate().map(|(index, model)| {
            let choice = model.clone();
            style.control(cx, ("grok-build-model", index), model.clone(),
                editor.candidate.as_ref() == Some(model),
                move |view, cx| view.choose_grok_build_model(&choice, cx))
        }))
    })
    .when_some(editor.candidate.as_ref(), |card, model| {
        let reviewed = model.clone();
        let accepted = !editor.accepted_usage;
        card.child(style.muted(style.t(
            "The test sends a short sample with no meeting content. When you request an answer in a meeting, Grok Build sends your question and relevant meeting context, including transcript text, to xAI.",
            "Тест отправляет короткий запрос без данных встречи. Когда вы запрашиваете ответ на встрече, Grok Build отправляет xAI ваш вопрос и относящийся к нему контекст встречи, включая текст расшифровки.",
        )))
        .child(style.muted(style.t(
            "The test and answers use the current account's plan. If that account permits usage beyond the plan, xAI may charge for it.",
            "Тест и ответы используют подписку текущего аккаунта. Если в аккаунте разрешено использование сверх лимита, xAI может начислить плату.",
        )))
        .child(style.control(cx, "grok-build-accept",
            if editor.accepted_usage {
                style.t("Accepted · Usage and possible charges", "Принято · Расход лимита и возможная плата")
            } else {
                style.t("Accept usage and possible charges", "Принять расход лимита и возможную плату")
            }, editor.accepted_usage, move |view, cx| view.set_grok_build_usage(&reviewed, accepted, cx)))
        .when(editor.accepted_usage, |card| {
            let reviewed = model.clone();
            card.child(style.control(
                cx, "grok-build-test-model",
                format!("{} · {model}", style.t("Test and use", "Проверить и использовать")),
                true, move |view, cx| view.run_grok_build_command(Command::Verify(reviewed.clone()), cx),
            ))
        })
    })
}

fn error_text(error: &Failure, style: Style) -> &'static str {
    match error {
        Failure::Desktop(DesktopGrokBuildError::Connection(grok)
            | DesktopGrokBuildError::Response(LlmError::GrokBuild(grok))) => match grok {
            GrokBuildError::NotInstalled => style.t(
                "Install the official Grok Build client, then return here.",
                "Установите официальный клиент Grok Build и вернитесь сюда.",
            ),
            GrokBuildError::SignInRequired | GrokBuildError::SignInFailed => style.t(
                "Sign in to the official client with a grok.com account and load its models.",
                "Войдите в официальный клиент с аккаунтом grok.com и загрузите его модели.",
            ),
            GrokBuildError::ModelUnavailable => style.t(
                "The selected model is unavailable to this account. Reload the catalog.",
                "Выбранная модель недоступна этому аккаунту. Обновите каталог.",
            ),
            GrokBuildError::IncompatibleRuntime | GrokBuildError::InvalidResponse => style.t(
                "Grok Build returned an unsupported response. Update the official client and try again.",
                "Grok Build вернул неподдерживаемый ответ. Обновите официальный клиент и повторите попытку.",
            ),
            _ => style.t(
                "Grok Build could not finish. Check the connection and account usage before retrying.",
                "Grok Build не завершил запрос. Проверьте подключение и расход лимита перед повтором.",
            ),
        },
        Failure::Desktop(DesktopGrokBuildError::SelectionChanged | DesktopGrokBuildError::ReloadRequired) => style.t(
            "Review the saved answer connection and try again.",
            "Проверьте сохранённое подключение для ответов и повторите попытку.",
        ),
        _ => style.t(
            "Grok Build setup could not finish. Check the client and try again.",
            "Настройка Grok Build не завершилась. Проверьте клиент и повторите попытку.",
        ),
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
}
