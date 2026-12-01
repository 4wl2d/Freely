use super::view::Style;
use super::{Desktop, SetupWindow};
use freely_desktop::grok_build::{DesktopGrokBuild, DesktopGrokBuildError, VerifiedGrokBuildModel};
use freely_llm::{desktop_api_credential_store, GrokBuildError, LlmError};
use freely_storage::{ApiAnswerSettings, DesktopSettingsStore};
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
                .is_some_and(|desktop| desktop.meeting.is_none() && !desktop.stopping)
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

    fn toggle_grok_build_usage(&mut self, cx: &mut Context<Self>) {
        if self.display_ui_hidden() {
            return;
        }
        if let Some(editor) = self
            .grok_build_settings
            .as_mut()
            .filter(|editor| editor.job.is_none() && editor.candidate.is_some())
        {
            editor.accepted_usage = !editor.accepted_usage;
            cx.notify();
        }
    }

    fn verify_grok_build_model(&mut self, cx: &mut Context<Self>) {
        let Some(model) = self
            .grok_build_settings
            .as_ref()
            .and_then(|editor| editor.candidate.clone().filter(|_| editor.accepted_usage))
        else {
            return;
        };
        self.run_grok_build_command(Command::Verify(model), cx);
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
        let Some(desktop) = self
            .desktop
            .as_ref()
            .filter(|desktop| desktop.meeting.is_none() && !desktop.stopping)
        else {
            return;
        };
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
                    Ok(Effect::Catalog(models)) => editor.models = Some(models),
                    Ok(Effect::Verified(client, proof)) => {
                        let Some(desktop) = this
                            .desktop
                            .as_mut()
                            .filter(|desktop| desktop.meeting.is_none() && !desktop.stopping)
                        else {
                            return;
                        };
                        match client.commit_verified_model(*proof) {
                            Ok(committed) => {
                                desktop.settings = committed.settings;
                                editor.candidate = None;
                                if let Some(retired) = committed.retired_api {
                                    editor.credential_cleanup_failed =
                                        retire_api_credential(&desktop.settings_store, &retired)
                                            .is_err();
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
                    Err(error) => editor.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn disconnect_grok_build(&mut self, cx: &mut Context<Self>) {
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
        let Some(desktop) = self
            .desktop
            .as_mut()
            .filter(|desktop| desktop.meeting.is_none() && !desktop.stopping)
        else {
            return;
        };
        let Some(saved) = desktop.settings.grok_build_answer.as_ref() else {
            return;
        };
        match DesktopGrokBuild::disconnect_saved(&desktop.settings_store, saved) {
            Ok(settings) => {
                desktop.settings = settings;
                *editor = GrokBuildSettings::default();
            }
            Err(error) => {
                editor.error = Some(Failure::Desktop(error));
                if let Ok(settings) = desktop.settings_store.read_existing() {
                    desktop.settings = settings;
                }
            }
        }
        cx.notify();
    }
}

fn retire_api_credential(
    store: &DesktopSettingsStore,
    retired: &ApiAnswerSettings,
) -> anyhow::Result<()> {
    let _writer = store.open_writer()?;
    let current = store.read_existing()?;
    if current.api_answer.as_ref().is_none_or(|selected| {
        selected.provider != retired.provider || selected.credential_id != retired.credential_id
    }) {
        desktop_api_credential_store(retired).delete()?;
    }
    Ok(())
}

pub(super) fn render(
    desktop: &Desktop,
    editor: &GrokBuildSettings,
    style: Style,
    cx: &Context<SetupWindow>,
) -> Div {
    let card = style.box_()
        .child(div().text_xl().font_weight(FontWeight::SEMIBOLD).child("Grok Build"))
        .child(style.control(cx, "grok-build-back", style.t("Back to preparation", "К подготовке встречи"), false, SetupWindow::close_grok_build_settings))
        .child(style.muted(style.t(
            "Freely uses the account signed in to the official Grok Build client on this PC. The client keeps your sign-in. Changing that account in Grok Build affects future requests.",
            "Freely использует аккаунт официального клиента Grok Build на этом компьютере. Входом управляет клиент. Смена аккаунта в Grok Build влияет на последующие запросы.",
        )))
        .when_some(desktop.settings.grok_build_answer.as_ref(), |card, saved| {
            card.child(style.muted(format!("{} · {}", style.t("Selected model", "Выбранная модель"), saved.model)))
                .when(editor.job.is_none(), |card| card.child(style.control(
                    cx, "grok-build-disconnect",
                    style.t("Disconnect in Freely", "Отключить в Freely"),
                    false, SetupWindow::disconnect_grok_build,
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
    card.child(
        div().flex().flex_wrap().gap_2()
            .child(style.control(
                cx, "grok-build-sign-in", style.t("Sign in to Grok Build", "Войти в Grok Build"), false,
                |view, cx| view.run_grok_build_command(Command::SignIn, cx),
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
            }, editor.accepted_usage, SetupWindow::toggle_grok_build_usage))
        .when(editor.accepted_usage, |card| card.child(style.control(
            cx, "grok-build-test-model",
            format!("{} · {model}", style.t("Test and use", "Проверить и использовать")),
            true, SetupWindow::verify_grok_build_model,
        )))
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
