//! Integration coverage for the public, platform-independent conversation API.
mod answers;
mod context;
mod diagnostics;
mod engine;
mod lifecycle;
mod questions;
mod summary;
mod transcript;
mod turns;
mod visual;

use freely_core::*;

fn segment(text: &str) -> TranscriptSegment {
    timed_segment(text, 1, 1.0, 2.0)
}

fn timed_segment(text: &str, sequence: u64, start_time: f64, end_time: f64) -> TranscriptSegment {
    TranscriptSegment {
        id: SegmentId::new(),
        source: AudioSource::SystemAudio,
        stream_epoch: SourceEpoch::default(),
        sequence,
        start_time,
        end_time,
        text: text.to_owned(),
        confidence: None,
        finality: TranscriptFinality::Final,
        revision: 1,
    }
}
