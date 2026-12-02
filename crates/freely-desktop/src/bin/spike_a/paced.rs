use super::{
    emit, read_pcm, source_name, EndpointTrack, Fixture, DENSE_SECONDS, FRAME_SAMPLES,
    HELDOUT_SECONDS, SAMPLE_RATE,
};
use anyhow::{bail, ensure, Context, Result};
use freely_stt::{SingleModelWorker, SttSource};
use serde_json::{json, Value};
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::sync::mpsc::{sync_channel, TrySendError};
use std::thread;
use std::time::{Duration, Instant};

const FRAME_RATE: usize = SAMPLE_RATE / FRAME_SAMPLES;
const FRAMES: usize = HELDOUT_SECONDS * FRAME_RATE;
const FRAME_INTERVAL: Duration = Duration::from_millis(20);
const MIN_INPUT_SPACING: Duration = Duration::from_millis(10);
const MAX_INPUT_LATENESS: Duration = Duration::from_millis(40);
const MAX_QUEUED_FRAMES: usize = 2 * FRAME_RATE;

#[derive(Clone, Copy)]
pub(super) struct Stamp<'a> {
    fixture: &'a str,
    started: Instant,
    boundaries: &'a [f64],
    pub(super) dequeue_delay: f64,
}

impl Stamp<'_> {
    pub(super) fn elapsed(self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    pub(super) fn decorate(self, row: &mut Value, source_end: f64, observed: f64) {
        row["fixture"] = json!(self.fixture);
        row["fixtureEnd"] = json!(source_end);
        row["wallElapsed"] = json!(observed);
    }

    pub(super) fn delay_since(self, audio_end: f64, observed: f64) -> Option<f64> {
        if !audio_end.is_finite() || audio_end <= 0.0 {
            return None;
        }
        let frame = (audio_end * FRAME_RATE as f64 - 1e-8).ceil().max(1.0) as usize;
        let available = self.boundaries.get(frame - 1)?;
        Some(observed - *available)
    }
}

pub(super) fn preload(
    corpus: &Path,
    track: &mut EndpointTrack,
    fixtures: Vec<Fixture>,
) -> Result<Vec<f32>> {
    let mut pcm = Vec::with_capacity(FRAMES * FRAME_SAMPLES);
    for fixture in fixtures {
        pcm.extend(read_pcm(corpus, &fixture)?);
        track.add_reference(fixture);
    }
    ensure!(
        pcm.len() == FRAMES * FRAME_SAMPLES,
        "unexpected paced PCM size"
    );
    ensure!(
        track
            .reference
            .iter()
            .all(|word| word.end.is_some_and(f64::is_finite)),
        "paced AMI requires timed reference word ends"
    );
    track.reference.sort_by(|a, b| {
        a.start
            .total_cmp(&b.start)
            .then_with(|| a.channel.cmp(&b.channel))
    });
    Ok(pcm)
}

fn fixture_id(source: SttSource) -> String {
    format!(
        "{}-EN2001a-{}-{}",
        source_name(source),
        DENSE_SECONDS,
        DENSE_SECONDS + HELDOUT_SECONDS
    )
}

fn write_new(path: &Path, value: &Value) -> Result<()> {
    let mut file = File::options().write(true).create_new(true).open(path)?;
    serde_json::to_writer_pretty(&mut file, value)?;
    file.write_all(b"\n")?;
    Ok(())
}

pub(super) fn replay(
    directory: &Path,
    output: &mut impl Write,
    worker: &SingleModelWorker,
    local: &mut EndpointTrack,
    remote: &mut EndpointTrack,
    local_pcm: &[f32],
    remote_pcm: &[f32],
) -> Result<()> {
    let local_id = fixture_id(local.source);
    let remote_id = fixture_id(remote.source);
    let tracks = [(&*local, &local_id), (&*remote, &remote_id)];
    let fixture_rows: Vec<_> = tracks
        .iter()
        .map(|(track, id)| {
            json!({
                "id": id, "sourceStart": DENSE_SECONDS, "duration": HELDOUT_SECONDS,
                "words": track.reference,
            })
        })
        .collect();
    let plan_rows: Vec<_> = tracks
        .iter()
        .map(|(track, id)| {
            json!({
                "source": source_name(track.source), "fixture": id,
            })
        })
        .collect();
    write_new(&directory.join("paced-fixtures.json"), &json!(fixture_rows))?;
    write_new(&directory.join("paced-replay-plan.json"), &json!(plan_rows))?;

    emit(
        output,
        json!({
            "event": "clock", "clock": "monotonic", "unit": "seconds",
            "origin": "before_paced_input", "sampleRate": SAMPLE_RATE,
        }),
    )?;
    let started = Instant::now();
    thread::scope(|scope| -> Result<()> {
        let (send, receive) = sync_channel(MAX_QUEUED_FRAMES);
        let feeder = scope.spawn(move || -> Result<()> {
            let mut previous = started;
            for frame in 1..=FRAMES {
                let nominal = started + FRAME_INTERVAL * frame as u32;
                let target = nominal.max(previous + MIN_INPUT_SPACING);
                if let Some(wait) = target.checked_duration_since(Instant::now()) {
                    thread::sleep(wait);
                }
                let available = Instant::now();
                ensure!(
                    available >= target,
                    "paced audio frame {frame} woke before its target"
                );
                let late = available.saturating_duration_since(nominal);
                ensure!(
                    late <= MAX_INPUT_LATENESS,
                    "paced audio frame {frame} was {:.3} ms late (limit {} ms)",
                    late.as_secs_f64() * 1000.0,
                    MAX_INPUT_LATENESS.as_millis()
                );
                match send.try_send((frame, (available - started).as_secs_f64())) {
                    Ok(()) => {}
                    Err(TrySendError::Full(_)) => {
                        bail!("paced audio queue overflow at frame {frame}")
                    }
                    Err(TrySendError::Disconnected(_)) => return Ok(()),
                }
                previous = available;
            }
            Ok(())
        });
        let playback = (|| -> Result<()> {
            let mut boundaries = Vec::with_capacity(FRAMES);
            for expected in 1..=FRAMES {
                let (frame, available) = receive.recv().context("paced input ended early")?;
                ensure!(frame == expected, "unexpected paced audio frame {frame}");
                let dequeue_delay = started.elapsed().as_secs_f64() - available;
                boundaries.push(available);
                let sample_end = frame * FRAME_SAMPLES;
                let first = sample_end - FRAME_SAMPLES;
                let source_end = frame as f64 / FRAME_RATE as f64;
                for (track, id) in [(&*local, &local_id), (&*remote, &remote_id)] {
                    emit(
                        output,
                        json!({
                            "event": "input", "source": source_name(track.source), "fixture": id,
                            "frameIndex": frame, "endSample": sample_end, "fixtureEnd": source_end,
                            "wallElapsed": available,
                        }),
                    )?;
                }
                let eof = frame == FRAMES;
                let (local_pending, local_reason) =
                    local.offer(&local_pcm[first..sample_end], eof, worker);
                let (remote_pending, remote_reason) =
                    remote.offer(&remote_pcm[first..sample_end], eof, worker);
                let stamp = Stamp {
                    fixture: &local_id,
                    started,
                    boundaries: &boundaries,
                    dequeue_delay,
                };
                local.resolve(output, local_pending, local_reason, Some(stamp))?;
                remote.resolve(
                    output,
                    remote_pending,
                    remote_reason,
                    Some(Stamp {
                        fixture: &remote_id,
                        ..stamp
                    }),
                )?;
            }
            Ok(())
        })();
        drop(receive);
        feeder
            .join()
            .map_err(|_| anyhow::anyhow!("paced audio feeder panicked"))??;
        playback
    })
}
