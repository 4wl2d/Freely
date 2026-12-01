use crate::run::Message;
use freely_desktop::macos_model::bundled_speech_model;
use freely_stt::{ModelInstallError, ModelInstallProgress, ModelInstaller};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc::UnboundedSender;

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
    Unavailable,
}

pub(super) struct ModelInfo {
    pub name: String,
    pub location: PathBuf,
    pub total_bytes: u64,
}

pub(super) struct ModelPreparation {
    pub info: Option<ModelInfo>,
    pub state: ModelState,
}

pub(super) struct ModelController {
    installer: Arc<ModelInstaller>,
    cancel: Option<Arc<AtomicBool>>,
    send: UnboundedSender<Message>,
}

impl ModelController {
    pub fn open(send: UnboundedSender<Message>) -> (Option<Self>, ModelPreparation) {
        let bundled = std::env::current_exe()
            .map_err(anyhow::Error::from)
            .and_then(|executable| bundled_speech_model(&executable));
        match bundled {
            Ok((_, installer)) => {
                let info = ModelInfo {
                    name: installer.manifest.id.clone(),
                    location: installer.installation_path(),
                    total_bytes: installer.manifest.bytes,
                };
                let mut controller = Self {
                    installer: Arc::new(installer),
                    cancel: None,
                    send,
                };
                let state = controller.spawn(false, ModelState::Checking);
                (
                    Some(controller),
                    ModelPreparation {
                        info: Some(info),
                        state,
                    },
                )
            }
            Err(error) => {
                eprintln!("Freely speech model resources: {error}");
                (
                    None,
                    ModelPreparation {
                        info: None,
                        state: ModelState::Unavailable,
                    },
                )
            }
        }
    }

    pub fn download(&mut self) -> ModelState {
        self.spawn(true, ModelState::Downloading)
    }

    pub fn finished(&mut self) {
        self.cancel = None;
    }

    pub fn cancel(&self) {
        if let Some(cancel) = &self.cancel {
            cancel.store(true, Ordering::Release);
        }
    }

    fn spawn(&mut self, install: bool, started: ModelState) -> ModelState {
        let installer = self.installer.clone();
        let send = self.send.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let result = std::thread::Builder::new()
            .name("freely-model-preparation".into())
            .spawn(move || {
                let result = if install {
                    install_model(&installer, worker_cancel, &send)
                } else {
                    installer.verified_installation(&worker_cancel)
                };
                let state = match result {
                    Ok(_) => ModelState::Ready,
                    Err(ModelInstallError::NotInstalled) => ModelState::Missing,
                    Err(ModelInstallError::Cancelled) => ModelState::Cancelled,
                    Err(error) => ModelState::Failed(error),
                };
                let _ = send.send(Message::ModelFinished(state));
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
                    let _ = send.send(Message::ModelProgress(installer.progress()));
                }
            }
        }
    })
}
