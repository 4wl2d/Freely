//! Preview-only audio, answers and presentation for packaged QA.

use anyhow::{ensure, Context};
use freely_app::{AudioCaptureBackend, SystemAudioSelection};
use freely_audio::{monotonic_uptime_seconds, AudioCaptureError, AudioIngress};
use freely_llm::{LlmError, LlmEvent, LlmEventStream, LlmProviding, LlmRequest, XaiError};
use freely_platform_mac::presentation_window::PresentationWindow;
use objc2_foundation::MainThreadMarker;
use parking_lot::Mutex;
use std::fmt::Write as _;
use std::future::Future;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

const SAMPLE_RATE: f64 = 16_000.0;
const SAMPLES_PER_FRAME: usize = 320;
const BYTES_PER_FRAME: usize = SAMPLES_PER_FRAME * size_of::<f32>();
const FRAME_INTERVAL: Duration = Duration::from_millis(20);
const MAX_FIXTURE_BYTES: u64 = 32 * 1024 * 1024;

pub(super) fn evidence_marker(name: &str) -> Option<PathBuf> {
    freely_mac_host::local::preview_evidence_id()
        .and_then(|_| std::env::var_os("FREELY_PREVIEW_FIXTURE"))
        .map(|directory| Path::new(&directory).join(name))
}

/// A single explicit QA approval for a fixed, in-memory source and answer.
/// The same native window draws the real Presentation output.
pub(super) struct FixturePresentation {
    marker: PathBuf,
    consumed: bool,
    visible_revision: Option<u64>,
    window: Option<PresentationWindow>,
}

impl FixturePresentation {
    pub(super) fn new() -> Option<Self> {
        Some(Self {
            marker: evidence_marker("presentation-approved")?,
            consumed: false,
            visible_revision: None,
            window: None,
        })
    }

    pub(super) fn tick(&mut self, mtm: MainThreadMarker, visible_revision: Option<u64>) {
        let approved = self.marker.is_file();
        if !approved
            || self.visible_revision != visible_revision
            || self
                .window
                .as_ref()
                .is_some_and(PresentationWindow::is_closed)
        {
            drop(self.window.take());
        }
        if !approved || self.consumed {
            return;
        }
        // Seeing the approval while hidden also consumes it. Showing the
        // panel later cannot re-open this fixture output.
        self.consumed = true;
        let Some(revision) = visible_revision else {
            return;
        };
        let (width, height) = (640, 360);
        let mut bgra = Vec::with_capacity(width * height * 4);
        for _ in 0..height {
            for column in 0..width {
                bgra.extend_from_slice(if column < width / 2 {
                    &[32, 156, 32, 255]
                } else {
                    &[166, 50, 35, 255]
                });
            }
        }
        let window = PresentationWindow::new(mtm);
        window.show();
        if window.set_frame(width, height, width * 4, bgra).is_ok() {
            window.set_approved_answer(Some(super::presentation::passages(
                "Approved fixture presentation answer.",
            )));
            self.visible_revision = Some(revision);
            self.window = Some(window);
        }
    }

    pub(super) fn is_drained(&self) -> bool {
        self.window.is_none()
    }
}

pub(super) struct FixtureCapture {
    microphone: FixtureSource,
    system: FixtureSource,
}

impl FixtureCapture {
    pub(super) fn open(directory: &Path) -> anyhow::Result<Self> {
        ensure!(
            directory.is_absolute(),
            "Preview fixture path must be absolute"
        );
        Ok(Self {
            microphone: FixtureSource::open(&directory.join("local.f32"))?,
            system: FixtureSource::open(&directory.join("remote.f32"))?,
        })
    }
}

struct FixtureSource {
    samples: Arc<[u8]>,
    playback: Mutex<Option<JoinHandle<()>>>,
}

impl FixtureSource {
    fn open(path: &Path) -> anyhow::Result<Self> {
        let file = std::fs::File::open(path)
            .with_context(|| format!("Cannot open audio fixture {}", path.display()))?;
        let mut bytes = Vec::new();
        file.take(MAX_FIXTURE_BYTES + 1).read_to_end(&mut bytes)?;
        ensure!(
            !bytes.is_empty()
                && (bytes.len() as u64) <= MAX_FIXTURE_BYTES
                && bytes.len().is_multiple_of(size_of::<f32>()),
            "Expected non-empty 16 kHz float PCM in {}",
            path.display()
        );
        Ok(Self {
            samples: bytes.into(),
            playback: Mutex::new(None),
        })
    }

    fn start(&self, ingress: Arc<AudioIngress>) -> Result<(), AudioCaptureError> {
        let mut playback = self.playback.lock();
        if playback.is_some() {
            return Err(AudioCaptureError::Configuration(
                "Audio fixture is already playing.".into(),
            ));
        }
        let samples = self.samples.clone();
        *playback = Some(tokio::spawn(async move {
            let mut tick = tokio::time::interval(FRAME_INTERVAL);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut timestamp = monotonic_uptime_seconds();
            loop {
                // Trailing silence lets the ordinary VAD finalize the last utterance.
                for bytes in samples
                    .chunks(BYTES_PER_FRAME)
                    .chain(std::iter::repeat_n(&[][..], 50))
                {
                    tick.tick().await;
                    if !ingress.is_accepting() {
                        return;
                    }
                    let mut frame = [0.0; SAMPLES_PER_FRAME];
                    for (sample, encoded) in frame.iter_mut().zip(bytes.as_chunks::<4>().0) {
                        *sample = f32::from_le_bytes(*encoded);
                    }
                    ingress.offer(&frame, SAMPLE_RATE, timestamp);
                    timestamp += FRAME_INTERVAL.as_secs_f64();
                }
            }
        }));
        Ok(())
    }

    async fn stop(&self) {
        let playback = self.playback.lock().take();
        if let Some(playback) = playback {
            playback.abort();
            let _ = playback.await;
        }
    }
}

impl AudioCaptureBackend for FixtureCapture {
    fn start_microphone(
        &self,
        _device_uid: Option<String>,
        ingress: Arc<AudioIngress>,
    ) -> Pin<Box<dyn Future<Output = Result<(), AudioCaptureError>> + Send + '_>> {
        Box::pin(async move { self.microphone.start(ingress) })
    }

    fn stop_microphone(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(self.microphone.stop())
    }

    fn start_system(
        &self,
        _selection: SystemAudioSelection,
        ingress: Arc<AudioIngress>,
    ) -> Pin<Box<dyn Future<Output = Result<(), AudioCaptureError>> + Send + '_>> {
        Box::pin(async move { self.system.start(ingress) })
    }

    fn stop_system(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(self.system.stop())
    }
}

#[derive(Default)]
pub(super) struct FixtureProvider {
    stream: Mutex<Option<JoinHandle<()>>>,
    network_error_marker: Option<PathBuf>,
}

impl FixtureProvider {
    pub(super) fn new(network_error_marker: Option<PathBuf>) -> Self {
        Self {
            network_error_marker,
            ..Self::default()
        }
    }
}

impl LlmProviding for FixtureProvider {
    fn stream(
        &self,
        _request: LlmRequest,
    ) -> Pin<Box<dyn Future<Output = Result<LlmEventStream, LlmError>> + Send + '_>> {
        Box::pin(async {
            self.cancel_all().await;
            if self
                .network_error_marker
                .as_ref()
                .is_some_and(|marker| marker.is_file())
            {
                return Err(XaiError::Network.into());
            }
            let (send, receive) = mpsc::channel(4);
            *self.stream.lock() = Some(tokio::spawn(async move {
                let mut tail = " finished.".to_string();
                // Keep a scrollable answer available for the packaged panel check.
                for row in 1..=36 {
                    write!(tail, "\nPreview fixture row {row}.").expect("write to String");
                }
                for text in ["Preview fixture answer".to_string(), tail] {
                    tokio::select! {
                        _ = send.closed() => return,
                        _ = tokio::time::sleep(Duration::from_secs(2)) => (),
                    }
                    if send.send(Ok(LlmEvent::TextDelta(text))).await.is_err() {
                        return;
                    }
                }
                let _ = send.send(Ok(LlmEvent::Completed)).await;
            }));
            Ok(receive)
        })
    }

    fn cancel_all(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async {
            let stream = self.stream.lock().take();
            if let Some(stream) = stream {
                stream.abort();
                let _ = stream.await;
            }
        })
    }
}
