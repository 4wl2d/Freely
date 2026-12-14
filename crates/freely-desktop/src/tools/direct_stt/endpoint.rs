//! Pair the held-out microphone and system tracks, preserving their own VAD windows.
//! The paced mode adds a wall clock while using the same endpoint and scoring events.
use super::{
    emit, load_fixtures, read_pcm, source_name, Fixture, Peaks, ReferenceQuestion, ReferenceWord,
    DECODE_STEP, DENSE_SECONDS, FRAME_SAMPLES, HELDOUT_SECONDS,
};
use anyhow::Result;
use freely_audio::SpeechWindow;
use freely_stt::tdt::{MAX_MODEL_SAMPLES, SAMPLE_RATE};
use freely_stt::{SingleModelWorker, SttSource};
use serde_json::json;
use std::io::Write;
use std::path::Path;
use std::time::Instant;

#[path = "paced.rs"]
mod paced;

struct EndpointTrack {
    source: SttSource,
    engine: &'static str,
    window: SpeechWindow,
    frames: usize,
    last_decode_end: usize,
    vad_seconds: f64,
    reference: Vec<ReferenceWord>,
    questions: Vec<ReferenceQuestion>,
    next_question: usize,
    previous_words: Vec<String>,
    finalized_text: String,
}

impl EndpointTrack {
    fn new(source: SttSource, window: SpeechWindow, engine: &'static str) -> Self {
        Self {
            source,
            engine,
            window,
            frames: 0,
            last_decode_end: 0,
            vad_seconds: 0.0,
            reference: Vec::new(),
            questions: Vec::new(),
            next_question: 0,
            previous_words: Vec::new(),
            finalized_text: String::new(),
        }
    }

    fn add_reference(&mut self, mut fixture: Fixture) {
        self.reference.extend(fixture.words);
        fixture.questions.sort_by(|a, b| a.end.total_cmp(&b.end));
        self.questions.extend(fixture.questions);
    }

    fn offer(
        &mut self,
        pcm: &[f32],
        eof: bool,
        worker: &SingleModelWorker,
    ) -> (
        Option<freely_stt::WorkerRequestHandle>,
        Option<&'static str>,
    ) {
        let start = Instant::now();
        let offset = self.frames * FRAME_SAMPLES;
        self.window.append(pcm, offset as f64 / SAMPLE_RATE as f64);
        self.frames += 1;
        let source_end = self.frames * FRAME_SAMPLES;
        let reason = if self.window.samples.len() == MAX_MODEL_SAMPLES {
            Some("maximumWindow")
        } else if self.window.should_finalize() {
            Some("silence")
        } else if eof && self.window.active() {
            Some("endOfFixture")
        } else {
            None
        };
        let should_decode = self.window.can_decode()
            && (reason.is_some() || source_end - self.last_decode_end >= DECODE_STEP);
        self.vad_seconds += start.elapsed().as_secs_f64();
        let pending = should_decode.then(|| {
            self.last_decode_end = source_end;
            worker.submit(self.source, 2, self.window.samples.clone())
        });
        (pending, reason)
    }

    fn resolve(
        &mut self,
        output: &mut impl Write,
        pending: Option<freely_stt::WorkerRequestHandle>,
        reason: Option<&str>,
        timing: Option<paced::Stamp<'_>>,
    ) -> Result<()> {
        let hypothesis = pending.map(|request| request.recv()).transpose()?;
        let observed = timing.map(paced::Stamp::elapsed);
        let source = source_name(self.source);
        let end = (self.frames * FRAME_SAMPLES) as f64 / SAMPLE_RATE as f64;
        if let Some(hypothesis) = &hypothesis {
            let mut row = json!({
                "event": "partial", "engine": self.engine, "source": source, "sourceEnd": end,
                "inferenceSeconds": hypothesis.processing_ms / 1_000.0, "backlogSeconds": 0.0,
                "text": hypothesis.text,
            });
            if let (Some(timing), Some(observed)) = (timing, observed) {
                timing.decorate(&mut row, end, observed);
                row["backlogSeconds"] = json!(timing.dequeue_delay);
                row["finalDecode"] = json!(reason.is_some());
                row["text"] = json!(format!("{}{}", self.finalized_text, hypothesis.text));
            }
            emit(output, row)?;
        }
        if let Some(reason) = reason {
            let text = hypothesis
                .as_ref()
                .map_or("", |hypothesis| &hypothesis.text);
            let start = self.window.start_time();
            let mut row = json!({
                "event": "final", "engine": self.engine, "source": source, "sourceEnd": end,
                "windowStart": start, "reason": reason, "decoded": hypothesis.is_some(),
                "text": text,
            });
            if let (Some(timing), Some(observed)) = (timing, observed) {
                timing.decorate(&mut row, end, observed);
                if reason == "silence" && !text.trim().is_empty() {
                    let reference_end = self
                        .reference
                        .iter()
                        .filter_map(|word| word.end.map(|time| time - DENSE_SECONDS as f64))
                        .filter(|time| *time > start && *time <= end)
                        .max_by(f64::total_cmp);
                    if let Some(latency) =
                        reference_end.and_then(|time| timing.delay_since(time, observed))
                    {
                        row["finalizationFromReferenceSeconds"] = json!(latency);
                    }
                }
                if !text.trim().is_empty() {
                    self.finalized_text.push_str(text.trim());
                    self.finalized_text.push(' ');
                }
            }
            emit(output, row)?;
            self.previous_words.extend(normalized_words(text));
            while let Some(question) = self.questions.get(self.next_question) {
                let question_end = question.end - DENSE_SECONDS as f64;
                if question_end > end {
                    break;
                }
                let words = normalized_words(&question.text);
                let tail = &words[words.len().saturating_sub(2)..];
                let recognized = hypothesis.is_some()
                    && question_end >= start
                    && !tail.is_empty()
                    && self
                        .previous_words
                        .windows(tail.len())
                        .any(|window| window == tail);
                let mut row = json!({
                    "event": "questionFinal", "engine": self.engine, "source": source,
                    "sourceEnd": end, "windowStart": start, "questionEnd": question_end,
                    "questionReference": question.text, "recognizedTail": recognized,
                });
                if let (Some(timing), Some(observed)) = (timing, observed) {
                    timing.decorate(&mut row, end, observed);
                    row["delaySeconds"] =
                        json!(timing.delay_since(question_end, observed).unwrap_or(-1.0));
                }
                emit(output, row)?;
                self.next_question += 1;
            }
            let removed = self.previous_words.len().saturating_sub(20);
            self.previous_words.drain(..removed);
            self.last_decode_end = self.frames * FRAME_SAMPLES;
            self.window.reset();
        }
        Ok(())
    }
}

fn normalized_words(text: &str) -> Vec<String> {
    text.split(|letter: char| !letter.is_ascii_alphanumeric() && letter != '\'')
        .filter(|word| !word.is_empty())
        .map(str::to_ascii_lowercase)
        .collect()
}

pub(super) fn heldout_replay(
    corpus: &Path,
    output: &mut impl Write,
    worker: &SingleModelWorker,
    peaks: &mut Peaks,
    paced_dir: Option<&Path>,
    engine: &'static str,
) -> Result<()> {
    let load = |source| {
        load_fixtures(
            &corpus.join(format!("{}-endpoint-heldout.json", source_name(source))),
            "heldout",
            DENSE_SECONDS,
            HELDOUT_SECONDS,
        )
    };
    let mut local = EndpointTrack::new(SttSource::LocalUser, SpeechWindow::local_default(), engine);
    let mut remote = EndpointTrack::new(
        SttSource::SystemAudio,
        SpeechWindow::system_default(),
        engine,
    );
    let local_fixtures = load(local.source)?;
    let remote_fixtures = load(remote.source)?;
    if let Some(directory) = paced_dir {
        let local_pcm = paced::preload(corpus, &mut local, local_fixtures)?;
        let remote_pcm = paced::preload(corpus, &mut remote, remote_fixtures)?;
        paced::replay(
            directory,
            output,
            worker,
            &mut local,
            &mut remote,
            &local_pcm,
            &remote_pcm,
        )?;
    } else {
        let fixture_count = local_fixtures.len();
        for (index, (local_fixture, remote_fixture)) in
            local_fixtures.into_iter().zip(remote_fixtures).enumerate()
        {
            let local_pcm = read_pcm(corpus, &local_fixture)?;
            let remote_pcm = read_pcm(corpus, &remote_fixture)?;
            local.add_reference(local_fixture);
            remote.add_reference(remote_fixture);
            let (local_frames, _) = local_pcm.as_chunks::<FRAME_SAMPLES>();
            let (remote_frames, _) = remote_pcm.as_chunks::<FRAME_SAMPLES>();
            for (frame_index, (local_frame, remote_frame)) in
                local_frames.iter().zip(remote_frames).enumerate()
            {
                let eof = index + 1 == fixture_count
                    && (frame_index + 1) * FRAME_SAMPLES == MAX_MODEL_SAMPLES;
                let (local_pending, local_reason) = local.offer(local_frame, eof, worker);
                let (remote_pending, remote_reason) = remote.offer(remote_frame, eof, worker);
                local.resolve(output, local_pending, local_reason, None)?;
                remote.resolve(output, remote_pending, remote_reason, None)?;
                if frame_index % 16 == 0 {
                    peaks.sample();
                }
            }
        }
    }
    for mut track in [local, remote] {
        track.reference.sort_by(|a, b| {
            a.start
                .total_cmp(&b.start)
                .then_with(|| a.channel.cmp(&b.channel))
        });
        let reference = track
            .reference
            .iter()
            .map(|word| word.text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        emit(
            output,
            json!({
                "event": "end", "engine": track.engine, "source": source_name(track.source), "paced": paced_dir.is_some(),
                "audioSeconds": HELDOUT_SECONDS, "frames20ms": track.frames,
                "vadCPUSeconds": track.vad_seconds, "reference": reference,
                "annotatedQuestionCount": track.questions.len(),
            }),
        )?;
    }
    Ok(())
}
