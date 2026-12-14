//! One bounded commit queue owns audio ranges, deadlines and server item IDs.
//! Acknowledgements bind ranges in send order. Text can arrive before its
//! acknowledgement, and finals can arrive out of order. Only release a ready
//! prefix while connected, then retire the remaining assigned turns on close.

use super::events::ServerEvent;
use crate::transcript::{take_sequence, MAX_TRANSCRIPT_BYTES};
use freely_audio::StreamingSpeechSource;
use freely_core::{SegmentId, TranscriptEvent, TranscriptFinality, TranscriptSegment};
use freely_stt::CloudSpeechError;
use std::{
    collections::{HashMap, VecDeque},
    ops::Range,
};
use tokio::time::Instant;

const SAMPLE_RATE: f64 = super::SAMPLE_RATE as f64;
const MAX_PENDING_ITEMS: usize = 16;
const MAX_IDENTIFIER_BYTES: usize = 256;
const RECENT_IDS: usize = 512;

struct Commit {
    samples: Range<u64>,
    sent_at: Instant,
    item_id: Option<String>,
}

enum Terminal {
    Complete(String),
    Unintelligible,
}

struct Position {
    sequence: u64,
    start: u64,
    end: Option<u64>,
}

struct Item {
    id: SegmentId,
    position: Option<Position>,
    text: String,
    revision: u64,
    terminal: Option<Terminal>,
}

impl Item {
    fn new() -> Self {
        Self {
            id: SegmentId::new(),
            position: None,
            text: String::new(),
            revision: 0,
            terminal: None,
        }
    }

    fn retraction(&self, source: StreamingSpeechSource) -> Option<TranscriptEvent> {
        let sequence = self.position.as_ref()?.sequence;
        (self.revision > 0).then_some(TranscriptEvent::Retract {
            id: self.id,
            source: source.source,
            stream_epoch: source.stream_epoch,
            revision: self.revision + 1,
            sequence: Some(sequence),
        })
    }

    fn segment(
        &mut self,
        source: StreamingSpeechSource,
        origin: f64,
        end: u64,
        text: String,
        finality: TranscriptFinality,
    ) -> Option<TranscriptSegment> {
        let position = self.position.as_ref()?;
        self.revision += 1;
        Some(TranscriptSegment {
            id: self.id,
            source: source.source,
            stream_epoch: source.stream_epoch,
            sequence: position.sequence,
            start_time: capture_time(origin, position.start),
            end_time: capture_time(origin, end),
            text,
            confidence: None,
            finality,
            revision: self.revision,
        })
    }
}

pub(super) struct TurnLedger {
    sent_samples: u64,
    turn_start: u64,
    commits: VecDeque<Commit>,
    source: StreamingSpeechSource,
    origin: f64,
    items: HashMap<String, Item>,
    recent_events: VecDeque<String>,
    finished_items: VecDeque<String>,
    last_acknowledged: Option<String>,
}

pub(super) enum Response {
    Events(Vec<TranscriptEvent>),
    SessionExpired,
}

impl TurnLedger {
    pub(super) fn new(source: StreamingSpeechSource, origin: f64) -> Self {
        Self {
            sent_samples: 0,
            turn_start: 0,
            commits: VecDeque::new(),
            source,
            origin,
            items: HashMap::new(),
            recent_events: VecDeque::new(),
            finished_items: VecDeque::new(),
            last_acknowledged: None,
        }
    }

    pub(super) fn record_audio(&mut self, count: u64) -> Result<(), CloudSpeechError> {
        self.sent_samples = self
            .sent_samples
            .checked_add(count)
            .ok_or(CloudSpeechError::Protocol)?;
        Ok(())
    }

    pub(super) fn uncommitted_samples(&self) -> u64 {
        self.sent_samples - self.turn_start
    }

    pub(super) fn commits_full(&self) -> bool {
        self.commits.len() >= MAX_PENDING_ITEMS
    }

    /// Called only after the commit message finishes writing to the socket.
    pub(super) fn record_commit(&mut self, sent_at: Instant) {
        debug_assert!(!self.commits_full() && self.uncommitted_samples() != 0);
        self.commits.push_back(Commit {
            samples: self.turn_start..self.sent_samples,
            sent_at,
            item_id: None,
        });
        self.turn_start = self.sent_samples;
    }

    pub(super) fn oldest_commit(&self) -> Option<Instant> {
        self.commits.front().map(|commit| commit.sent_at)
    }

    fn first_unassigned(&self) -> Option<usize> {
        self.commits
            .iter()
            .position(|commit| commit.item_id.is_none())
    }

    pub(super) fn receive(
        &mut self,
        text: &str,
        next_sequence: &mut u64,
    ) -> Result<Response, CloudSpeechError> {
        let event: ServerEvent =
            serde_json::from_str(text).map_err(|_| CloudSpeechError::Protocol)?;
        if matches!(&event, ServerEvent::Error { error } if error.code.as_deref() == Some("session_expired"))
        {
            return Ok(Response::SessionExpired);
        }
        self.apply(event, next_sequence).map(Response::Events)
    }

    fn apply(
        &mut self,
        event: ServerEvent,
        next_sequence: &mut u64,
    ) -> Result<Vec<TranscriptEvent>, CloudSpeechError> {
        match event {
            ServerEvent::Committed {
                event_id,
                item_id,
                previous_item_id,
            } => {
                if !self.accept(event_id, &item_id, 0)? {
                    return Ok(Vec::new());
                }
                self.acknowledge(item_id, previous_item_id, next_sequence)
            }
            ServerEvent::Delta {
                event_id,
                item_id,
                content_index,
                delta,
            } => {
                if !self.accept(event_id, &item_id, content_index)? || delta.is_empty() {
                    return Ok(Vec::new());
                }
                self.delta(item_id, delta, next_sequence)
            }
            ServerEvent::Completed {
                event_id,
                item_id,
                content_index,
                transcript,
            } => {
                if !self.accept(event_id, &item_id, content_index)? {
                    return Ok(Vec::new());
                }
                if transcript.len() > MAX_TRANSCRIPT_BYTES {
                    return Err(CloudSpeechError::Protocol);
                }
                self.terminal(item_id, Terminal::Complete(transcript))
            }
            ServerEvent::Failed {
                event_id,
                item_id,
                content_index,
                error,
            } => {
                if !self.accept(event_id, &item_id, content_index)? {
                    return Ok(Vec::new());
                }
                if error.code.as_deref() != Some("audio_unintelligible") {
                    return Err(error.classify());
                }
                self.terminal(item_id, Terminal::Unintelligible)
            }
            ServerEvent::Error { error } => Err(error.classify()),
            ServerEvent::Other => Ok(Vec::new()),
        }
    }

    /// A later result can already be complete but waiting for an earlier
    /// commit. Retire all acknowledged turns in audio order on every exit,
    /// including a transport failure or a local capture break.
    pub(super) fn retire(&mut self) -> Vec<TranscriptEvent> {
        let mut events = Vec::new();
        while let Some(commit) = self.commits.pop_front() {
            if let Some(id) = commit.item_id {
                events.extend(self.finish(&id));
            }
        }
        events.extend(
            self.items
                .drain()
                .filter_map(|(_, item)| item.retraction(self.source)),
        );
        events
    }

    pub(super) fn expire(&mut self) -> Vec<TranscriptEvent> {
        // Unacknowledged items have no trusted audio assignment. Mark those
        // commits and the current open turn as one unfinished tail.
        let start = self
            .first_unassigned()
            .map(|index| self.commits[index].samples.start)
            .unwrap_or(self.turn_start);
        let mut events = self.retire();
        if start < self.sent_samples {
            events.push(crate::decoding_gap(
                self.source,
                capture_time(self.origin, start),
                capture_time(self.origin, self.sent_samples),
            ));
        }
        events
    }

    #[cfg(test)]
    fn has_pending_results(&self) -> bool {
        !self.items.is_empty() || !self.commits.is_empty()
    }

    fn accept(
        &mut self,
        event_id: Option<String>,
        item_id: &str,
        content_index: u32,
    ) -> Result<bool, CloudSpeechError> {
        if content_index != 0 || !valid_id(item_id) {
            return Err(CloudSpeechError::Protocol);
        }
        if let Some(event_id) = event_id {
            if !valid_id(&event_id) {
                return Err(CloudSpeechError::Protocol);
            }
            if self.recent_events.contains(&event_id) {
                return Ok(false);
            }
            remember(&mut self.recent_events, event_id);
        }
        Ok(!self
            .finished_items
            .iter()
            .any(|finished| finished == item_id))
    }

    fn item(&mut self, item_id: String) -> Result<&mut Item, CloudSpeechError> {
        if self.items.len() >= MAX_PENDING_ITEMS && !self.items.contains_key(&item_id) {
            return Err(CloudSpeechError::Protocol);
        }
        Ok(self.items.entry(item_id).or_insert_with(Item::new))
    }

    fn acknowledge(
        &mut self,
        item_id: String,
        previous_item_id: Option<String>,
        next_sequence: &mut u64,
    ) -> Result<Vec<TranscriptEvent>, CloudSpeechError> {
        if self.items.get(&item_id).is_some_and(|item| {
            item.position
                .as_ref()
                .is_some_and(|position| position.end.is_some())
        }) {
            return Ok(Vec::new());
        }
        if let Some(previous) = previous_item_id {
            if self.last_acknowledged.as_deref() != Some(previous.as_str()) {
                return Err(CloudSpeechError::Protocol);
            }
        }
        let index = self.first_unassigned().ok_or(CloudSpeechError::Protocol)?;
        let range = self.commits[index].samples.clone();
        // An early delta has already bound this audio range to an item. A conflicting
        // acknowledgement would misattribute published text, so fail closed.
        if self.items.iter().any(|(id, item)| {
            id != &item_id
                && item
                    .position
                    .as_ref()
                    .is_some_and(|position| position.start == range.start && position.end.is_none())
        }) {
            return Err(CloudSpeechError::Protocol);
        }
        let source = self.source;
        let origin = self.origin;
        let item = self.item(item_id.clone())?;
        if let Some(position) = &mut item.position {
            if position.start != range.start {
                return Err(CloudSpeechError::Protocol);
            }
            position.end = Some(range.end);
        } else {
            item.position = Some(Position {
                sequence: take_sequence(next_sequence)?,
                start: range.start,
                end: Some(range.end),
            });
        }
        let mut events = if item.terminal.is_none() && item.revision == 0 {
            emit_partial(item, source, origin, range.end)
        } else {
            Vec::new()
        };
        self.last_acknowledged = Some(item_id.clone());
        self.commits[index].item_id = Some(item_id);
        self.finish_ready(&mut events);
        Ok(events)
    }

    fn delta(
        &mut self,
        item_id: String,
        delta: String,
        next_sequence: &mut u64,
    ) -> Result<Vec<TranscriptEvent>, CloudSpeechError> {
        let unassigned = self
            .first_unassigned()
            .map(|index| self.commits[index].samples.clone());
        let turn_start = self.turn_start;
        let sent_samples = self.sent_samples;
        let can_bind_current = unassigned.is_none()
            && turn_start < sent_samples
            && !self.items.iter().any(|(id, item)| {
                id != &item_id
                    && item
                        .position
                        .as_ref()
                        .is_none_or(|position| position.end.is_none())
            });
        if !self.items.contains_key(&item_id) && !can_bind_current && unassigned.is_none() {
            return Err(CloudSpeechError::Protocol);
        }
        let source = self.source;
        let origin = self.origin;
        let item = self.item(item_id)?;
        if item.terminal.is_some() {
            return Ok(Vec::new());
        }
        if item.text.len().saturating_add(delta.len()) > MAX_TRANSCRIPT_BYTES {
            return Err(CloudSpeechError::Protocol);
        }
        item.text.push_str(&delta);
        if item.position.is_none() && can_bind_current {
            item.position = Some(Position {
                sequence: take_sequence(next_sequence)?,
                start: turn_start,
                end: None,
            });
        }
        let Some(position) = &item.position else {
            // This item stays private until an acknowledgement assigns its range.
            return Ok(Vec::new());
        };
        let end = position
            .end
            .or_else(|| {
                unassigned
                    .filter(|range| range.start == position.start)
                    .map(|range| range.end)
            })
            .unwrap_or(sent_samples);
        Ok(emit_partial(item, source, origin, end))
    }

    fn terminal(
        &mut self,
        item_id: String,
        terminal: Terminal,
    ) -> Result<Vec<TranscriptEvent>, CloudSpeechError> {
        let committed = self.items.get(&item_id).is_some_and(|item| {
            item.position
                .as_ref()
                .is_some_and(|position| position.end.is_some())
        });
        if !committed && self.first_unassigned().is_none() {
            return Err(CloudSpeechError::Protocol);
        }
        let item = self.item(item_id)?;
        if item.terminal.is_none() {
            item.text.clear();
            item.terminal = Some(terminal);
        }
        let mut events = Vec::new();
        self.finish_ready(&mut events);
        Ok(events)
    }

    fn finish_ready(&mut self, events: &mut Vec<TranscriptEvent>) {
        // OpenAI may finish turn B before A. Keep B private until every
        // preceding committed item is ready, even if B's audio range is known.
        while self
            .commits
            .front()
            .and_then(|commit| commit.item_id.as_ref())
            .and_then(|id| self.items.get(id))
            .is_some_and(|item| item.terminal.is_some())
        {
            let id = self
                .commits
                .pop_front()
                .and_then(|commit| commit.item_id)
                .expect("ready committed item");
            events.extend(self.finish(&id));
        }
    }

    fn finish(&mut self, item_id: &str) -> Vec<TranscriptEvent> {
        let Some((id, mut item)) = self.items.remove_entry(item_id) else {
            return Vec::new();
        };
        remember(&mut self.finished_items, id);
        let Some((start, end)) = item
            .position
            .as_ref()
            .and_then(|position| position.end.map(|end| (position.start, end)))
        else {
            return Vec::new();
        };
        match item.terminal.take() {
            Some(Terminal::Complete(text)) if !text.trim().is_empty() => item
                .segment(
                    self.source,
                    self.origin,
                    end,
                    text,
                    TranscriptFinality::Final,
                )
                .map(TranscriptEvent::Finalize)
                .into_iter()
                .collect(),
            Some(Terminal::Unintelligible) | None => item
                .retraction(self.source)
                .into_iter()
                .chain(std::iter::once(crate::decoding_gap(
                    self.source,
                    capture_time(self.origin, start),
                    capture_time(self.origin, end),
                )))
                .collect(),
            _ => item.retraction(self.source).into_iter().collect(),
        }
    }
}

fn valid_id(id: &str) -> bool {
    crate::http::valid_identifier(id, MAX_IDENTIFIER_BYTES)
}

fn remember(ids: &mut VecDeque<String>, id: String) {
    if ids.len() == RECENT_IDS {
        ids.pop_front();
    }
    ids.push_back(id);
}

fn capture_time(origin: f64, sample: u64) -> f64 {
    (origin + sample as f64 / SAMPLE_RATE).max(0.0)
}

fn emit_partial(
    item: &mut Item,
    source: StreamingSpeechSource,
    origin: f64,
    end: u64,
) -> Vec<TranscriptEvent> {
    if item.text.trim().is_empty() {
        return Vec::new();
    }
    item.segment(
        source,
        origin,
        end,
        item.text.clone(),
        TranscriptFinality::Partial,
    )
    .map(TranscriptEvent::Upsert)
    .into_iter()
    .collect()
}

#[cfg(test)]
mod tests;
