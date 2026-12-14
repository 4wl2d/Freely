use anyhow::{ensure, Context, Result};
use freely_audio::{AudioIngress, AudioIngressBatch, CapturedAudio};
use freely_platform_mac::audio_capture::{CoreAudioInputStream, QaAudioClockAnchor};
use freely_platform_mac::audio_tap::QaAudioPlayer;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

const FIXTURE_BUNDLE: &str = "local.freely.capture-fixture";
const PCM_NAME: &str = "audio.f32";
const INDEX_NAME: &str = "audio.json";
const NS: f64 = 1_000_000_000.0;
const MAX_SAMPLES: usize = 16 * 1024 * 1024;
const MAX_PACKETS: usize = 65_536;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Packet {
    sequence: u64,
    first_sample: usize,
    sample_count: usize,
    first_sample_host_ns: u64,
    last_sample_host_ns: u64,
    end_host_ns: u64,
}

#[derive(Default)]
struct Recording {
    sample_rate_hz: f64,
    samples: Vec<f32>,
    packets: Vec<Packet>,
}

impl Recording {
    fn retain(&mut self, batch: AudioIngressBatch, origin_ns: u64) -> Result<()> {
        ensure!(batch.losses.is_empty(), "The QA audio tap dropped samples.");
        for frame in batch.frames {
            self.append(frame, origin_ns)?;
        }
        Ok(())
    }

    fn append(&mut self, frame: CapturedAudio, origin_ns: u64) -> Result<()> {
        ensure!(
            frame.sequence == self.packets.len() as u64 + 1,
            "A QA audio packet is missing."
        );
        ensure!(
            (8_000.0..=384_000.0).contains(&frame.sample_rate)
                && !frame.samples.is_empty()
                && frame.samples.iter().all(|value| value.is_finite()),
            "A QA audio packet has an invalid rate or PCM."
        );
        let sample_count = frame.samples.len();
        ensure!(
            sample_count <= MAX_SAMPLES.saturating_sub(self.samples.len())
                && self.packets.len() < MAX_PACKETS,
            "The QA audio capture exceeded its bounds."
        );
        let elapsed_ns = frame.timestamp * NS;
        ensure!(
            (0.0..=3_600.0 * NS).contains(&elapsed_ns),
            "A QA audio packet has an invalid host timestamp."
        );
        let first_sample_host_ns = origin_ns
            .checked_add(elapsed_ns.round() as u64)
            .context("QA audio timestamp overflow")?;
        let period_ns = NS / frame.sample_rate;
        if let Some(previous) = self.packets.last() {
            ensure!(
                self.sample_rate_hz == frame.sample_rate,
                "The audio sample rate changed."
            );
            let tolerance_ns = (period_ns / 2.0).ceil() as u64;
            ensure!(
                first_sample_host_ns > previous.last_sample_host_ns
                    && first_sample_host_ns.abs_diff(previous.end_host_ns) <= tolerance_ns,
                "QA audio packet timestamps are discontinuous."
            );
        }
        let last_sample_host_ns = first_sample_host_ns
            .checked_add(((sample_count - 1) as f64 * period_ns).round() as u64)
            .context("QA audio timestamp overflow")?;
        let end_host_ns = first_sample_host_ns
            .checked_add((sample_count as f64 * period_ns).round() as u64)
            .context("QA audio timestamp overflow")?;
        self.sample_rate_hz = frame.sample_rate;
        self.packets.push(Packet {
            sequence: frame.sequence,
            first_sample: self.samples.len(),
            sample_count,
            first_sample_host_ns,
            last_sample_host_ns,
            end_host_ns,
        });
        self.samples.extend(frame.samples);
        Ok(())
    }
}

pub(super) fn record(pid: i32, bundle_id: String, seconds: u64, directory: &Path) -> Result<()> {
    ensure!(
        pid > 0 && bundle_id == FIXTURE_BUNDLE,
        "QA audio evidence requires the explicitly selected CaptureFixture PID."
    );
    ensure!(
        directory.is_absolute(),
        "Use a new absolute QA evidence directory."
    );
    let parent = directory
        .parent()
        .context("Missing QA evidence parent")?
        .canonicalize()?;
    let metadata = parent.metadata()?;
    ensure!(
        metadata.is_dir()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.mode() & 0o077 == 0,
        "The QA evidence parent must be a private directory owned by this user."
    );
    let directory = parent.join(directory.file_name().context("Missing QA evidence name")?);
    DirBuilder::new().mode(0o700).create(&directory)?;

    let ingress = Arc::new(AudioIngress::default());
    let (stream, start, player) =
        CoreAudioInputStream::start_qa_process_tap(pid, bundle_id, ingress.clone())?;
    let deadline = Instant::now() + Duration::from_secs(seconds);
    eprintln!("READY: recording audio from the selected CaptureFixture.");
    let mut recording = Recording::default();
    while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
        ensure!(
            ingress.is_accepting(),
            "The QA audio stream stopped before the deadline."
        );
        if let Some(error) = ingress.snapshot().failure {
            anyhow::bail!("The QA audio stream failed: {error}");
        }
        recording.retain(ingress.drain_batch(), start.core_audio_ns)?;
        std::thread::sleep(remaining.min(Duration::from_millis(20)));
    }
    recording.retain(stream.finish_qa()?, start.core_audio_ns)?;
    let end = QaAudioClockAnchor::sample()?;
    let final_state = ingress.snapshot();
    ensure!(
        !recording.packets.is_empty()
            && recording.packets.len() as u64 == final_state.received_frames
            && final_state.dropped_seconds == 0.0
            && final_state.failure.is_none()
            && recording
                .packets
                .last()
                .is_some_and(|packet| packet.end_host_ns <= end.host_after_ns)
            && recording
                .samples
                .iter()
                .any(|sample| sample.abs() > 0.000_01),
        "The QA audio evidence is incomplete or silent."
    );

    write_capture(&directory, player, recording, start, end)?;
    println!("{}", directory.join(INDEX_NAME).display());
    Ok(())
}

fn create_private(path: &Path) -> Result<File> {
    Ok(OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?)
}

fn write_capture(
    directory: &Path,
    player: QaAudioPlayer,
    recording: Recording,
    start: QaAudioClockAnchor,
    end: QaAudioClockAnchor,
) -> Result<()> {
    let mut audio = BufWriter::new(create_private(&directory.join(PCM_NAME))?);
    let mut hash = Sha256::new();
    for sample in &recording.samples {
        let bytes = sample.to_le_bytes();
        hash.update(bytes);
        audio.write_all(&bytes)?;
    }
    audio.flush()?;
    audio.get_ref().sync_all()?;
    let sha256: String = hash
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let receipt = serde_json::json!({
        "schemaVersion": 1,
        "clock": "macos_uptime_raw",
        "source": "coreaudio_application_tap",
        "playerPid": player.pid,
        "playerBundleId": player.bundle_id,
        "playerExecutable": player.executable,
        "playerStartedUnixMicros": player.started_unix_micros,
        "format": "f32le_mono",
        "sampleRateHz": recording.sample_rate_hz,
        "sampleCount": recording.samples.len(),
        "startAnchor": start,
        "endAnchor": end,
        "firstObservedSampleHostNs": recording.packets.first().map(|packet| packet.first_sample_host_ns),
        "observedEndHostNs": recording.packets.last().map(|packet| packet.end_host_ns),
        "capture": {"path": PCM_NAME, "sha256": sha256},
        "packets": recording.packets,
    });
    let staging = directory.join(".audio-index.tmp");
    let mut index = create_private(&staging)?;
    serde_json::to_writer_pretty(&mut index, &receipt)?;
    index.write_all(b"\n")?;
    index.sync_all()?;
    fs::hard_link(&staging, directory.join(INDEX_NAME))?;
    let _ = fs::remove_file(&staging);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(sequence: u64, elapsed_ns: u64) -> CapturedAudio {
        CapturedAudio {
            samples: vec![0.25, -0.5, 0.75],
            sample_rate: 8_000.0,
            timestamp: elapsed_ns as f64 / NS,
            sequence,
        }
    }

    #[test]
    fn nanoseconds_and_pcm_are_preserved_across_adjacent_packets() {
        let origin = (1 << 54) + 1;
        let mut recording = Recording::default();
        recording.append(frame(1, 123), origin).unwrap();
        recording.append(frame(2, 375_123), origin).unwrap();
        assert_eq!(recording.packets[0].first_sample_host_ns, origin + 123);
        assert_eq!(recording.packets[0].last_sample_host_ns, origin + 250_123);
        assert_eq!(recording.packets[1].first_sample_host_ns, origin + 375_123);
        assert_eq!(recording.packets[1].first_sample, 3);
        assert_eq!(recording.samples, [0.25, -0.5, 0.75, 0.25, -0.5, 0.75]);
    }

    #[test]
    fn missing_packets_and_sample_gaps_are_rejected() {
        let mut recording = Recording::default();
        recording.append(frame(1, 123), 1_000_000).unwrap();
        assert!(recording.append(frame(3, 375_123), 1_000_000).is_err());
        assert!(recording.append(frame(2, 500_123), 1_000_000).is_err());
        assert_eq!(recording.packets.len(), 1);
    }
}
