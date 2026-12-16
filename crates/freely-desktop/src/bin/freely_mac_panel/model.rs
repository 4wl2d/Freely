use crate::Message;
use freely_desktop::local_speech::{ResolvedLocalSpeech, WHISPER_ENGINE_LINKED};
use freely_storage::DesktopLocalSpeechModel;
use freely_stt::{ModelInstallError, ModelInstallProgress, ModelInstaller};
use gpui::WindowId;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc::UnboundedSender;
use uuid::Uuid;

#[derive(Debug)]
pub(super) enum ModelState {
    Checking,
    Missing,
    Downloading,
    Progress(ModelInstallProgress),
    Cancelling,
    Cancelled,
    Ready,
    Failed(ModelInstallError),
    EngineUnavailable,
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ModelAction {
    Download,
    Repair,
    Resume,
    Cancel,
}

impl ModelState {
    fn action(&self) -> Option<ModelAction> {
        match self {
            Self::Missing => Some(ModelAction::Download),
            Self::Failed(_) => Some(ModelAction::Repair),
            Self::Cancelled => Some(ModelAction::Resume),
            Self::Downloading | Self::Progress(_) => Some(ModelAction::Cancel),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ModelControlOrigin {
    Preparation,
    Settings(WindowId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ModelControl {
    pub(super) origin: ModelControlOrigin,
    pub(super) action: ModelAction,
    revision: Uuid,
}

pub(super) struct ModelInfo {
    pub name: String,
    pub location: PathBuf,
    pub total_bytes: u64,
}

pub(super) struct ModelPreparation {
    pub info: Option<ModelInfo>,
    pub state: ModelState,
    control_revision: Uuid,
}

impl ModelPreparation {
    pub(super) fn new(info: Option<ModelInfo>, state: ModelState) -> Self {
        Self {
            info,
            state,
            control_revision: Uuid::new_v4(),
        }
    }

    pub(super) fn needs_settings_check(cached: Option<&Self>, entered_section: bool) -> bool {
        cached.is_none_or(|model| entered_section && matches!(model.state, ModelState::Ready))
    }

    pub(super) fn control(
        &self,
        origin: ModelControlOrigin,
        selecting: bool,
    ) -> Option<ModelControl> {
        let action = self.state.action()?;
        (!selecting || action == ModelAction::Cancel).then_some(ModelControl {
            origin,
            action,
            revision: self.control_revision,
        })
    }

    pub(super) fn set_state(&mut self, state: ModelState) {
        if self.state.action() != state.action() {
            self.renew_controls();
        }
        self.state = state;
    }

    pub(super) fn renew_controls(&mut self) {
        self.control_revision = Uuid::new_v4();
    }
}

pub(super) struct ModelController {
    identity: Arc<()>,
    installer: Arc<ModelInstaller>,
    cancel: Option<Arc<AtomicBool>>,
    send: UnboundedSender<Message>,
}

impl ModelController {
    pub fn open(
        selection: &DesktopLocalSpeechModel,
        send: UnboundedSender<Message>,
    ) -> (Option<Self>, ModelPreparation) {
        if !WHISPER_ENGINE_LINKED && matches!(selection, DesktopLocalSpeechModel::Whisper { .. }) {
            return (
                None,
                ModelPreparation::new(None, ModelState::EngineUnavailable),
            );
        }
        let bundled = std::env::current_exe()
            .map_err(anyhow::Error::from)
            .and_then(|executable| ResolvedLocalSpeech::resolve_macos(selection, &executable));
        match bundled {
            Ok((_, resolved)) => {
                let installer = match resolved {
                    ResolvedLocalSpeech::Parakeet(installer)
                    | ResolvedLocalSpeech::Whisper { installer, .. } => installer,
                };
                let info = ModelInfo {
                    name: installer.manifest.id.clone(),
                    location: installer.installation_path(),
                    total_bytes: installer.manifest.bytes,
                };
                let mut controller = Self {
                    identity: Arc::new(()),
                    installer: Arc::new(installer),
                    cancel: None,
                    send,
                };
                let state = controller.spawn(false, ModelState::Checking);
                (Some(controller), ModelPreparation::new(Some(info), state))
            }
            Err(error) => {
                eprintln!("Freely speech model resources: {error}");
                (None, ModelPreparation::new(None, ModelState::Unavailable))
            }
        }
    }

    pub fn download(&mut self) -> ModelState {
        self.spawn(true, ModelState::Downloading)
    }

    pub fn finished(&mut self) {
        self.cancel = None;
    }

    pub fn owns_event(&self, identity: &Arc<()>) -> bool {
        Arc::ptr_eq(&self.identity, identity)
    }

    pub fn cancel(&self) {
        if let Some(cancel) = &self.cancel {
            cancel.store(true, Ordering::Release);
        }
    }

    fn spawn(&mut self, install: bool, started: ModelState) -> ModelState {
        let installer = self.installer.clone();
        let identity = self.identity.clone();
        let send = self.send.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let result = std::thread::Builder::new()
            .name("freely-model-preparation".into())
            .spawn(move || {
                let result = if install {
                    install_model(&installer, worker_cancel, &identity, &send)
                } else {
                    installer.verified_installation(&worker_cancel)
                };
                let state = match result {
                    Ok(_) => ModelState::Ready,
                    Err(ModelInstallError::NotInstalled) => ModelState::Missing,
                    Err(ModelInstallError::Cancelled) => ModelState::Cancelled,
                    Err(error) => ModelState::Failed(error),
                };
                let _ = send.send(Message::ModelFinished(identity, state));
            });
        match result {
            Ok(_) => {
                self.cancel = Some(cancel);
                started
            }
            Err(_) => ModelState::Failed(ModelInstallError::StorageUnavailable),
        }
    }
}

impl Drop for ModelController {
    fn drop(&mut self) {
        self.cancel();
    }
}

fn install_model(
    installer: &ModelInstaller,
    cancel: Arc<AtomicBool>,
    identity: &Arc<()>,
    send: &UnboundedSender<Message>,
) -> Result<PathBuf, ModelInstallError> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| ModelInstallError::StorageUnavailable)?;
    runtime.block_on(async {
        let mut ticker = tokio::time::interval(Duration::from_millis(200));
        let installation = installer.install(cancel);
        tokio::pin!(installation);
        loop {
            tokio::select! {
                result = &mut installation => return result,
                _ = ticker.tick() => {
                    let _ = send.send(Message::ModelProgress(identity.clone(), installer.progress()));
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entering_sound_settings_rechecks_cached_ready_and_preserves_model_work() {
        assert!(ModelPreparation::needs_settings_check(None, true));
        let ready = ModelPreparation::new(None, ModelState::Ready);
        assert!(ModelPreparation::needs_settings_check(Some(&ready), true));
        assert!(!ModelPreparation::needs_settings_check(Some(&ready), false));

        for state in [
            ModelState::Checking,
            ModelState::Downloading,
            ModelState::Progress(ModelInstallProgress {
                phase: "Downloading model".into(),
                completed_bytes: 1,
                total_bytes: 10,
            }),
            ModelState::Cancelling,
            ModelState::Cancelled,
        ] {
            let model = ModelPreparation::new(None, state);
            assert!(!ModelPreparation::needs_settings_check(Some(&model), true));
        }
    }

    #[test]
    fn local_model_controls_expose_only_actions_allowed_in_each_phase() {
        let origin = ModelControlOrigin::Preparation;
        for (state, action) in [
            (ModelState::Missing, Some(ModelAction::Download)),
            (
                ModelState::Failed(ModelInstallError::InsufficientSpace { required: 1 }),
                Some(ModelAction::Repair),
            ),
            (ModelState::Cancelled, Some(ModelAction::Resume)),
            (ModelState::Downloading, Some(ModelAction::Cancel)),
            (ModelState::Checking, None),
            (ModelState::Cancelling, None),
            (ModelState::Ready, None),
            (ModelState::EngineUnavailable, None),
            (ModelState::Unavailable, None),
        ] {
            let model = ModelPreparation::new(None, state);
            assert_eq!(
                model.control(origin, false).map(|control| control.action),
                action
            );
            assert_eq!(
                model.control(origin, true).map(|control| control.action),
                action.filter(|action| *action == ModelAction::Cancel)
            );
        }
    }

    #[test]
    fn local_model_controls_reject_previous_windows_and_download_attempts() {
        let origin = ModelControlOrigin::Settings(WindowId::from(1));
        let mut model = ModelPreparation::new(None, ModelState::Downloading);
        let first_cancel = model.control(origin, false).unwrap();
        model.set_state(ModelState::Progress(ModelInstallProgress {
            phase: "Downloading model".into(),
            completed_bytes: 1,
            total_bytes: 10,
        }));
        assert_eq!(model.control(origin, false), Some(first_cancel));
        assert_ne!(
            model.control(ModelControlOrigin::Settings(WindowId::from(2)), false),
            Some(first_cancel)
        );

        model.set_state(ModelState::Cancelled);
        let resume = model.control(origin, false).unwrap();
        assert_eq!(resume.action, ModelAction::Resume);
        model.set_state(ModelState::Downloading);
        assert_ne!(model.control(origin, false), Some(first_cancel));
        assert_ne!(model.control(origin, false), Some(resume));
        let second_cancel = model.control(origin, false);
        model.renew_controls();
        assert_ne!(model.control(origin, false), second_cancel);
    }
}
