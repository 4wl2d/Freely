//! A single start can pause for speech consent or account verification.
//! Each continuation re-enters `advance_start` and compares the committed
//! selection. No GPUI task holds a settings writer across an await.
mod selection;

use super::{
    capture::NativeCapture,
    meeting_context::MeetingContext,
    session::{self, cloud_consent::SpeechStart, Meeting, MeetingAnswers},
    speech_setup::SpeechConsent,
    Desktop, SetupWindow,
};
use anyhow::{bail, ensure, Context as _, Result};
use freely_desktop::chatgpt_plan::{DesktopChatGptPlan, DesktopChatGptPlanError};
use freely_desktop::cloud_speech::{cloud_speech_credential_store, open_route, SpeechDisclosure};
use freely_desktop::grok_build::{DesktopGrokBuild, DesktopGrokBuildError};
use freely_desktop::pending_settings::PendingSettingsWork;
use freely_llm::{ChatGptPlanVault, SharedRequestBudget, WindowsChatGptPlanVault};
use freely_storage::{DesktopSettings, DesktopSettingsStore, InterfaceLanguage};
use gpui::{Context, Window};
use std::path::PathBuf;
use std::sync::Arc;
use uuid::Uuid;

struct PreparedPlanStart {
    expected: DesktopSettings,
    answers: MeetingAnswers,
}

pub(super) struct PendingSpeechStart {
    pub(super) id: Uuid,
    pub(super) consent: SpeechConsent,
    pub(super) disclosure: SpeechDisclosure,
    context: MeetingContext,
}

pub(super) struct PendingPlanStart {
    token: Arc<()>,
    abort: tokio::task::AbortHandle,
    context: MeetingContext,
    admission: freely_desktop::windows_session::CaptureAdmission,
}

impl PendingPlanStart {
    /// Tells this start from every other one.
    pub(super) fn token(&self) -> &Arc<()> {
        &self.token
    }
}

impl Drop for PendingPlanStart {
    fn drop(&mut self) {
        self.abort.abort();
    }
}

enum StartStep {
    RecheckModel,
    ConfirmSpeech(PendingSpeechStart),
    VerifyPlan {
        directory: PathBuf,
        consent: Option<SpeechConsent>,
        context: MeetingContext,
    },
    Started(Arc<Meeting>),
}

impl SetupWindow {
    pub(super) fn start_meeting(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.display_ui_hidden()
            || self.settings_window.is_some()
            || self.speech_consent.is_some()
            || self.native_dialog_open()
        {
            return;
        }
        let Some(context) = self.meeting_context_draft.as_ref().map_or_else(
            || Some(MeetingContext::default()),
            |draft| draft.snapshot(cx),
        ) else {
            if let Some(desktop) = self.desktop.as_mut() {
                let message = match desktop.settings.interface_language {
                    // The same words as the reason beside Start meeting.
                    InterfaceLanguage::English => "Finish the text in Meeting notes first",
                    InterfaceLanguage::Russian => "Сначала завершите ввод в заметках встречи",
                };
                desktop.fail_start(message.into());
                cx.notify();
            }
            return;
        };
        self.advance_start(None, None, context, window, cx);
    }

    pub(super) fn cancel_speech_consent(&mut self, cx: &mut Context<Self>) {
        self.speech_consent = None;
        cx.notify();
    }

    pub(super) fn confirm_speech_start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.native_dialog_open() {
            return;
        }
        if let Some(PendingSpeechStart {
            consent, context, ..
        }) = self.speech_consent.take()
        {
            self.advance_start(Some(consent), None, context, window, cx);
            cx.notify();
        }
    }

    pub(super) fn cancel_pending_plan_start(&mut self, cx: &mut Context<Self>) {
        if self.pending_plan_start.take().is_some() {
            cx.notify();
        }
    }

    fn advance_start(
        &mut self,
        consent: Option<SpeechConsent>,
        prepared_plan: Option<PreparedPlanStart>,
        context: MeetingContext,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.primary_window(window)
            || self.display_ui_hidden()
            || self.native_dialog_open()
            || self.actions.is_some()
            || self.settings_window.is_some()
            || self.speech_consent.is_some()
            || self.hint_shortcut_editor.is_some()
            || self
                .display_share
                .as_ref()
                .is_some_and(|owner| owner.confirming)
            || self.answer_setup.is_some()
            || self.speech_setup.is_some()
            || self.chatgpt_settings.is_some()
            || self.grok_build_settings.is_some()
            || self.pending_plan_start.is_some()
            || self.context_settings.is_some()
        {
            return;
        }
        let Some(desktop) = self
            .desktop
            .as_mut()
            .filter(|desktop| desktop.is_idle() && desktop.guide_allows_start())
        else {
            return;
        };
        if self.transcription_only && prepared_plan.is_some() {
            // A deferred connection must not undo a more recent opt-out.
            return;
        }
        match desktop.try_start(consent, prepared_plan, context, self.transcription_only) {
            Ok(StartStep::RecheckModel) => self.prepare_model(false, cx),
            Ok(StartStep::ConfirmSpeech(prompt)) => self.speech_consent = Some(prompt),
            Ok(StartStep::VerifyPlan {
                directory,
                consent,
                context,
            }) => self.begin_plan_start(directory, consent, context, cx),
            Ok(StartStep::Started(meeting)) => self.attach_meeting(meeting, window, cx),
            Err(error) => {
                desktop.note_start_failure(&error);
                desktop.fail_start(error.to_string());
            }
        }
        cx.notify();
    }

    fn begin_plan_start(
        &mut self,
        directory: PathBuf,
        consent: Option<SpeechConsent>,
        context: MeetingContext,
        cx: &mut Context<Self>,
    ) {
        let Some(desktop) = self.desktop.as_mut() else {
            return;
        };
        let expected = desktop.settings.clone();
        let recipient = expected.answer_recipient_id();
        let language = expected.interface_language;

        let admission = match freely_desktop::windows_session::Meeting::prepare_capture() {
            Ok(admission) => admission,
            Err(error) => {
                desktop.fail_start(error.to_string());
                cx.notify();
                return;
            }
        };
        let pending_settings = desktop.pending_settings.clone();
        // Register before scheduling. Cancellation may drop the catalog
        // lookup, but a renewal already in flight keeps its own durable lease.
        let durable_work = expected
            .chatgpt_answer
            .is_some()
            .then(|| pending_settings.track());
        let pending = Arc::new(());
        let job = desktop.runtime.spawn(async move {
            let _durable_work = durable_work;
            verify_plan(directory, expected, pending_settings).await
        });
        self.pending_plan_start = Some(PendingPlanStart {
            token: pending.clone(),
            abort: job.abort_handle(),
            context,
            admission,
        });
        let window = self.window;
        cx.spawn(async move |this, cx| {
            let result = job
                .await
                .context(localized(
                    language,
                    "The AI connection check stopped unexpectedly. Start the meeting again.",
                    "Проверка подключения ИИ неожиданно прервалась. Начните встречу снова.",
                ))
                .and_then(|result| result);
            let _ = window.update(cx, |_, window, cx| {
                this.update(cx, |this, cx| {
                    let Some(mut active) = this
                        .pending_plan_start
                        .take_if(|active| Arc::ptr_eq(&active.token, &pending))
                    else {
                        return;
                    };
                    match result.and_then(|prepared| {
                        active.admission.check()?;
                        Ok(prepared)
                    }) {
                        Ok(prepared) => this.advance_start(
                            consent,
                            Some(prepared),
                            std::mem::take(&mut active.context),
                            window,
                            cx,
                        ),
                        Err(error) => {
                            if let Some(desktop) = this.desktop.as_mut() {
                                if recipient.is_some()
                                    && recipient == desktop.settings.answer_recipient_id()
                                    && plan_requires_reconnect(&error)
                                {
                                    desktop.reject_answers();
                                }
                                desktop.fail_start(error.to_string());
                            }
                        }
                    }
                    cx.notify();
                })
            });
        })
        .detach();
        cx.notify();
    }
}

/// Start failures are shown to the user, so each one carries both languages.
fn localized(
    language: InterfaceLanguage,
    english: &'static str,
    russian: &'static str,
) -> &'static str {
    match language {
        InterfaceLanguage::English => english,
        InterfaceLanguage::Russian => russian,
    }
}

fn plan_requires_reconnect(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<DesktopChatGptPlanError>()
        .is_some_and(DesktopChatGptPlanError::requires_reconnect)
        || error
            .downcast_ref::<DesktopGrokBuildError>()
            .is_some_and(DesktopGrokBuildError::requires_reconnect)
}

async fn verify_plan(
    directory: PathBuf,
    expected: DesktopSettings,
    pending_settings: PendingSettingsWork,
) -> Result<PreparedPlanStart> {
    let budget = Arc::<SharedRequestBudget>::default();
    let answers = if let Some(selection) = expected.grok_build_answer.as_ref() {
        let client = DesktopGrokBuild::installed(directory)?;
        let provider = client
            .bind_selected_provider_with_preferences(
                selection,
                &expected.preferences.ai,
                budget.clone(),
            )
            .await?;
        MeetingAnswers::GrokBuild {
            provider: Arc::new(provider),
            budget,
        }
    } else {
        let selection = expected.chatgpt_answer.as_ref().context(localized(
            expected.interface_language,
            "The selected ChatGPT account is missing. Choose it again in AI answers.",
            "Выбранный аккаунт ChatGPT не найден. Выберите его снова в разделе «Ответы ИИ».",
        ))?;
        let store = DesktopSettingsStore::new(directory.clone());
        let vault = Arc::new(move |account| {
            WindowsChatGptPlanVault::open(&directory, account)
                .map(|vault| Box::new(vault) as Box<dyn ChatGptPlanVault>)
        });
        let actor = DesktopChatGptPlan::new(store, vault)?;
        let session = actor
            .bind_selected_session_with_pending_settings(
                selection,
                budget.clone(),
                &pending_settings,
            )
            .await?;
        MeetingAnswers::ChatGpt { session, budget }
    };
    Ok(PreparedPlanStart { expected, answers })
}

impl Desktop {
    fn try_start(
        &mut self,
        consent: Option<SpeechConsent>,
        plan: Option<PreparedPlanStart>,
        context: MeetingContext,
        transcription_only: bool,
    ) -> Result<StartStep> {
        // A key rotation cannot race comparison and the local credential read.
        let lock = self.settings_store.open_writer()?;
        let (selected, revision) = self.settings_store.read_with_revision()?;
        let Some(revision) = revision else {
            drop(lock);
            let language = self.settings.interface_language;
            self.settings = selected;
            self.settings.interface_language = language;
            self.onboarding = Some(super::Step::Welcome);
            self.chooser = None;
            self.sync_local_model();
            bail!("{}",match language {
                InterfaceLanguage::English=>"Saved meeting settings are missing. Set up Freely again before starting.",
                InterfaceLanguage::Russian=>"Сохранённые настройки встречи не найдены. Настройте Freely заново перед запуском.",
            });
        };
        let expected = plan
            .as_ref()
            .map_or(&self.settings, |prepared| &prepared.expected);
        let selection =
            selection::validate(expected, &selected, consent.as_ref(), transcription_only);
        // Reflect the committed settings even when the user must review them.
        self.settings = selected;
        if self.settings.cloud_speech.is_none()
            && self.local_model.selection != self.settings.local_speech
        {
            self.error = Some(
                localized(
                    self.settings.interface_language,
                    "The speech model changed. Freely is checking it. Start the meeting again when it is ready.",
                    "Модель речи изменилась. Freely проверяет её. Начните встречу снова, когда она будет готова.",
                )
                .into(),
            );
            return Ok(StartStep::RecheckModel);
        }
        selection?;
        ensure!(
            transcription_only || !self.answers_rejected(),
            "{}",
            match self.settings.interface_language {
                InterfaceLanguage::English =>
                    "Reconnect your answer provider or choose transcription only.",
                InterfaceLanguage::Russian =>
                    "Подключите ИИ заново или выберите только расшифровку.",
            }
        );
        ensure!(
            self.can_start(transcription_only),
            "{}",
            localized(
                self.settings.interface_language,
                "Freely is not ready to start. Review audio and transcription, then try again.",
                "Freely не готов к запуску. Проверьте звук и расшифровку и повторите попытку.",
            )
        );
        self.error = None;
        self.chooser = None;
        if let (Some(settings), None) = (&self.settings.cloud_speech, &consent) {
            let disclosure = SpeechDisclosure::for_meeting(
                settings,
                &self.settings.preferences.audio.speech_language,
            )
            .map_err(|_| {
                anyhow::Error::msg(match self.settings.interface_language {
                    InterfaceLanguage::English => {
                        "Verify the speech connection again or select local transcription."
                    }
                    InterfaceLanguage::Russian => {
                        "Проверьте подключение заново или выберите локальную расшифровку."
                    }
                })
            })?;
            return Ok(StartStep::ConfirmSpeech(PendingSpeechStart {
                disclosure,
                id: Uuid::new_v4(),
                consent: SpeechConsent {
                    settings: settings.clone(),
                    audio: self.settings.preferences.audio.clone(),
                },
                context,
            }));
        }

        let settings = self.settings.clone().for_meeting(transcription_only);
        let isolated = session::isolated::requested();
        ensure!(!isolated || session::isolated::eligible(&settings),"{}",match self.settings.interface_language {
            InterfaceLanguage::English=>"Freely can't use the saved settings for this meeting. Check Audio and AI answers.",
            InterfaceLanguage::Russian=>"Не удалось применить настройки к этой встрече. Проверьте звук и ответы ИИ.",
        });
        // ChatGPT is authenticated by the panel. The isolated child verifies
        // Grok itself, so the panel only verifies Grok for a direct QA session.
        let needs_plan = settings.chatgpt_answer.is_some()
            || (!isolated && settings.grok_build_answer.is_some());
        if needs_plan && plan.is_none() {
            let directory = self
                .settings_store
                .file_path()
                .parent()
                .context(localized(
                    self.settings.interface_language,
                    "Freely could not find its settings folder. Restart Freely and try again.",
                    "Freely не удалось найти папку настроек. Перезапустите Freely и повторите попытку.",
                ))?
                .to_owned();
            return Ok(StartStep::VerifyPlan {
                directory,
                consent,
                context,
            });
        }
        let answers = plan.map(|plan| plan.answers);
        let meeting = if isolated {
            let speech = match consent.as_ref() {
                Some(approved) => SpeechStart::approve(approved, &revision)?,
                None => SpeechStart::Local,
            };
            let plan = match (settings.chatgpt_answer.is_some(), answers) {
                (true, Some(MeetingAnswers::ChatGpt { session, budget })) => {
                    budget.configure(settings.preferences.ai.requests_per_minute);
                    Some(session)
                }
                (false, None) => None,
                _ => bail!(
                    "{}",
                    localized(
                        self.settings.interface_language,
                        "The ChatGPT connection is not ready for this meeting. Start the meeting again.",
                        "Подключение ChatGPT не готово для этой встречи. Начните встречу снова.",
                    )
                ),
            };
            // The child takes the same lock to verify the revision before capture.
            drop(lock);
            Meeting::start_isolated(
                revision,
                speech,
                context,
                transcription_only,
                &settings,
                plan,
                &self.runtime,
            )?
        } else {
            self.start_direct(settings, consent, answers, context)?
        };
        Ok(StartStep::Started(meeting))
    }

    fn start_direct(
        &self,
        settings: DesktopSettings,
        consent: Option<SpeechConsent>,
        prepared: Option<MeetingAnswers>,
        context: MeetingContext,
    ) -> Result<Arc<Meeting>> {
        let mut preferences = settings.preferences;
        if settings.grok_build_answer.is_some() || settings.custom_answer.is_some() {
            preferences.ai.automatic_answers = false;
        }
        let answers = if let Some(answers) = prepared {
            answers
        } else if let Some(custom) = settings.custom_answer.as_ref() {
            MeetingAnswers::custom(custom, &preferences.ai)?
        } else {
            MeetingAnswers::Desktop {
                local: settings.local_answer,
                api: settings.api_answer,
            }
        };
        let capture = Arc::new(NativeCapture::default());
        match (settings.cloud_speech.as_ref(), consent) {
            (Some(settings), Some(approved)) => {
                let vault = cloud_speech_credential_store(settings);
                let route =
                    open_route(settings, &preferences.audio.speech_language, vault.as_ref())?;
                Meeting::start_cloud(
                    capture,
                    preferences,
                    answers,
                    route.confirm(approved.audio),
                    context,
                    &self.runtime,
                )
            }
            (None, None) => {
                let engine = self.local_model.speech_engine(
                    &settings.local_speech,
                    &self.model_root,
                    &std::env::current_exe()?,
                    &preferences.audio.speech_language,
                )?;
                Meeting::start(
                    capture,
                    engine,
                    preferences,
                    answers,
                    context,
                    &self.runtime,
                )
            }
            _ => bail!(
                "{}",
                localized(
                    self.settings.interface_language,
                    selection::SPEECH_CHANGED.0,
                    selection::SPEECH_CHANGED.1,
                )
            ),
        }
    }
}
