use super::endpoint::EndpointField;
use super::SetupWindow;
use freely_llm::{LlmError, LocalAnswerConfiguration, LocalAnswerConnection};
use freely_storage::{LocalAnswerProfile, LocalAnswerSettings};
use gpui::{AppContext, Context, Entity, Subscription};
use std::sync::Arc;
use tokio::task::AbortHandle;

pub(super) const PROFILES: [(LocalAnswerProfile, &str); 3] = [
    (LocalAnswerProfile::Ollama, "Ollama"),
    (LocalAnswerProfile::LmStudio, "LM Studio"),
    (LocalAnswerProfile::LlamaServer, "llama-server"),
];
pub(super) const PAGE_SIZE: usize = 12;

pub(super) struct AnswerSetup {
    pub(super) input: Entity<EndpointField>,
    pub(super) profile: LocalAnswerProfile,
    pub(super) models: Option<Vec<String>>,
    pub(super) page: usize,
    pub(super) error: Option<String>,
    pub(super) probing: Option<Probe>,
    observed_address: String,
    revision: u64,
    job: Option<AbortHandle>,
    _watch_input: Subscription,
}

#[derive(Clone, Copy)]
pub(super) enum Probe {
    Catalog,
    Model,
}

enum ResultValue {
    Models(Vec<String>),
    Verified(LocalAnswerSettings),
}

impl AnswerSetup {
    fn clear(&mut self) {
        if let Some(job) = self.job.take() {
            job.abort();
        }
        self.revision = self.revision.wrapping_add(1);
        self.probing = None;
        self.models = None;
        self.page = 0;
        self.error = None;
    }
}

impl Drop for AnswerSetup {
    fn drop(&mut self) {
        if let Some(job) = self.job.take() {
            job.abort();
        }
    }
}

impl SetupWindow {
    pub(super) fn open_answers(&mut self, cx: &mut Context<Self>) {
        let Some(desktop) = self
            .desktop
            .as_ref()
            .filter(|desktop| desktop.meeting.is_none() && !desktop.stopping)
        else {
            return;
        };
        if self.answer_setup.is_some() {
            return;
        }
        let saved = desktop.settings.local_answer.as_ref();
        let profile = saved.map_or(LocalAnswerProfile::Ollama, |settings| settings.profile);
        let address = saved.map_or_else(
            || profile.default_endpoint().to_owned(),
            |settings| settings.endpoint.clone(),
        );
        let input = cx.new(|cx| EndpointField::new(address.clone(), cx));
        let watch_input = cx.observe(&input, |this, input, cx| {
            if let Some(editor) = this
                .answer_setup
                .as_mut()
                .filter(|editor| editor.input.entity_id() == input.entity_id())
            {
                let address = input.read(cx).value();
                if address != editor.observed_address {
                    editor.observed_address = address.to_owned();
                    editor.clear();
                    cx.notify();
                }
            }
        });
        self.answer_setup = Some(AnswerSetup {
            input,
            profile,
            models: None,
            page: 0,
            error: None,
            probing: None,
            revision: 0,
            job: None,
            observed_address: address,
            _watch_input: watch_input,
        });
        cx.notify();
    }

    pub(super) fn close_answers(&mut self, cx: &mut Context<Self>) {
        self.answer_setup = None;
        cx.notify();
    }

    pub(super) fn choose_answer_profile(
        &mut self,
        profile: LocalAnswerProfile,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self
            .answer_setup
            .as_mut()
            .filter(|editor| editor.profile != profile)
        else {
            return;
        };
        editor.clear();
        editor.profile = profile;
        editor.input.update(cx, |input, cx| {
            input.set(profile.default_endpoint().to_owned(), cx)
        });
        cx.notify();
    }

    pub(super) fn load_answer_models(&mut self, cx: &mut Context<Self>) {
        self.probe_answer(None, cx);
    }

    pub(super) fn verify_answer_model(&mut self, model: &str, cx: &mut Context<Self>) {
        self.probe_answer(Some(model.to_owned()), cx);
    }

    pub(super) fn disconnect_answers(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self
            .answer_setup
            .as_mut()
            .filter(|editor| editor.probing.is_none())
        else {
            return;
        };
        let Some(desktop) = self.desktop.as_mut() else {
            return;
        };
        editor.error = desktop
            .edit_settings(|settings| settings.local_answer = None)
            .err()
            .map(|error| error.to_string());
        cx.notify();
    }

    pub(super) fn answer_model_page(&mut self, next: bool, cx: &mut Context<Self>) {
        if let Some(editor) = self.answer_setup.as_mut() {
            let pages = editor
                .models
                .as_ref()
                .map_or(0, |models| models.len().div_ceil(PAGE_SIZE));
            editor.page = if next {
                (editor.page + 1).min(pages.saturating_sub(1))
            } else {
                editor.page.saturating_sub(1)
            };
            cx.notify();
        }
    }

    fn probe_answer(&mut self, model: Option<String>, cx: &mut Context<Self>) {
        let Some(editor) = self
            .answer_setup
            .as_mut()
            .filter(|editor| editor.probing.is_none())
        else {
            return;
        };
        let Some(desktop) = self.desktop.as_ref() else {
            return;
        };
        if model.as_ref().is_some_and(|model| {
            !editor
                .models
                .as_ref()
                .is_some_and(|models| models.contains(model))
        }) {
            return;
        }
        let input = editor.input.entity_id();
        let address = editor.input.read(cx).value().to_owned();
        if model.is_some() && address != editor.observed_address {
            return;
        }
        let profile = editor.profile;
        let mode = if model.is_some() {
            Probe::Model
        } else {
            editor.models = None;
            editor.page = 0;
            Probe::Catalog
        };
        editor.probing = Some(mode);
        editor.error = None;
        editor.revision = editor.revision.wrapping_add(1);
        let revision = editor.revision;
        let job = desktop
            .runtime
            .spawn(probe(profile, address.clone(), model));
        editor.job = Some(job.abort_handle());
        cx.spawn(async move |this, cx| {
            let result = job
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result.map_err(|error| error.to_string()));
            let _ = this.update(cx, |this, cx| {
                let Some(editor) = this.answer_setup.as_mut().filter(|editor| {
                    editor.input.entity_id() == input
                        && editor.revision == revision
                        && editor.input.read(cx).value() == address
                }) else {
                    return;
                };
                editor.job = None;
                editor.probing = None;
                match result {
                    Ok(ResultValue::Models(models)) => editor.models = Some(models),
                    Ok(ResultValue::Verified(saved)) => {
                        if let Some(desktop) = this.desktop.as_mut() {
                            let result = desktop
                                .edit_settings(|settings| settings.local_answer = Some(saved));
                            editor.error = result.err().map(|error| error.to_string());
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
}

async fn probe(
    profile: LocalAnswerProfile,
    endpoint: String,
    model: Option<String>,
) -> Result<ResultValue, LlmError> {
    let connection = LocalAnswerConnection::new(profile, &endpoint, None)?;
    if let Some(model) = model {
        let provider = connection.provider(LocalAnswerConfiguration::new(&model), Arc::default());
        provider.verify().await?;
        return Ok(ResultValue::Verified(LocalAnswerSettings {
            profile,
            endpoint,
            model,
        }));
    }
    Ok(ResultValue::Models(connection.models().await?))
}
