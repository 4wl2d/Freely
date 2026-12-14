use super::*;

#[test]
fn startup_modes_preserve_their_exact_wire_tags() {
    let kinds = [
        Kind::Start,
        Kind::Ready,
        Kind::Decode,
        Kind::Cancel,
        Kind::Transcript,
        Kind::Cancelled,
        Kind::Failed,
        Kind::DecodePartial,
    ];
    for (mode, first_tag) in [(Framing::ImmediateStart, 0), (Framing::ExplicitStart, 1)] {
        for (index, kind) in kinds.into_iter().enumerate() {
            let tag = first_tag + index as u8;
            let encoded = mode.encode(kind, 0, 0);
            if tag == 0 {
                assert!(encoded.is_err());
            } else {
                let bytes = encoded.unwrap();
                assert_eq!(bytes[0], tag);
                assert_eq!(mode.decode(bytes, 0).unwrap().kind, kind);
            }
        }
        for invalid in [0, 8 + first_tag, 255] {
            let mut bytes = [0; HEADER_BYTES];
            bytes[0] = invalid;
            assert!(mode.decode(bytes, 0).is_err());
        }
    }
}

#[test]
fn disconnect_retires_a_complete_job_before_inference() {
    for mode in [Framing::ImmediateStart, Framing::ExplicitStart] {
        let (reader, decoder) = mode.request_channel(1);
        let mut bytes = mode.encode(Kind::Decode, 1, 4).unwrap().to_vec();
        bytes.extend_from_slice(&0.25f32.to_le_bytes());
        assert_eq!(
            reader.read_from(bytes.as_slice()).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        let job = decoder.receive.try_recv().unwrap();
        assert_eq!(job.samples, [0.25]);
        assert!(job.cancelled.load(Ordering::Acquire));
    }
}

#[test]
fn reject_future_cancellation_and_overlapping_requests_before_reading_new_pcm() {
    for mode in [Framing::ImmediateStart, Framing::ExplicitStart] {
        for (kind, id, length) in [
            (Kind::Cancel, 2, 0),
            (Kind::Decode, 2, 4),
            (Kind::DecodePartial, 1, 4),
        ] {
            let (reader, decoder) = mode.request_channel(1);
            let mut bytes = mode.encode(Kind::Decode, 1, 4).unwrap().to_vec();
            bytes.extend_from_slice(&0.25f32.to_le_bytes());
            bytes.extend_from_slice(&mode.encode(kind, id, length).unwrap());
            assert_eq!(
                reader.read_from(bytes.as_slice()).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
            assert!(decoder
                .receive
                .try_recv()
                .unwrap()
                .cancelled
                .load(Ordering::Acquire));
        }
    }
}

#[test]
fn only_bounded_successful_transcripts_can_cross_the_wire() {
    let hypothesis = |text: String| SpeechHypothesis {
        text,
        confidence: None,
        token_count: 1,
        processing_ms: 0.5,
    };
    for mut reply in [
        Reply::inference(
            2,
            Err(SttError::InferenceFailed("private/path".into())),
            false,
        ),
        Reply::inference(2, Ok(hypothesis("a".repeat(MAX_RESPONSE_BYTES))), false),
    ] {
        assert_eq!(reply.kind, Kind::Failed);
        assert!(reply.payload.is_empty());
        reply.payload.push(0);
        assert!(reply.into_result(2).is_err());
    }
    let stale = Reply::inference(2, Ok(hypothesis("private".into())), true);
    assert_eq!(stale.kind, Kind::Cancelled);
    assert!(stale.payload.is_empty());
    assert!(stale.into_result(3).is_err());
}

#[derive(Default)]
struct WindowProbe {
    observed: Mutex<Vec<(usize, usize)>>,
}

impl SpeechEngine for WindowProbe {
    fn ensure_loaded(&self) -> Result<(), SttError> {
        Ok(())
    }
    fn unload(&self) {}
    fn is_loaded(&self) -> bool {
        true
    }
    fn backend_name(&self) -> &'static str {
        "buffer-probe"
    }

    fn transcribe(
        &self,
        samples: &[f32],
        _cancel: &AtomicBool,
    ) -> Result<SpeechHypothesis, SttError> {
        let mut observed = self.observed.lock();
        let expected = (observed.len() + 1) as f32;
        assert!(samples.iter().all(|sample| *sample == expected));
        observed.push((samples.as_ptr() as usize, samples.len()));
        Ok(SpeechHypothesis {
            text: String::new(),
            confidence: None,
            token_count: 0,
            processing_ms: 0.0,
        })
    }
}

#[test]
fn cancelling_a_request_clears_the_buffer_without_cancelling_its_successor() {
    for mode in [Framing::ImmediateStart, Framing::ExplicitStart] {
        let (reader, decoder) = mode.request_channel(4);
        let engine = WindowProbe::default();
        for (id, expected) in [(1, Kind::Cancelled), (2, Kind::Transcript)] {
            let mut packet = mode.encode(Kind::DecodePartial, id, 4).unwrap().to_vec();
            packet.extend_from_slice(&1.0f32.to_le_bytes());
            // A duplicate cancellation for the first ID arrives after the second submission.
            packet.extend_from_slice(&mode.encode(Kind::Cancel, 1, 0).unwrap());
            let stop = reader.read_requests(&mut packet.as_slice()).unwrap_err();
            assert_eq!(stop.kind(), io::ErrorKind::UnexpectedEof);
            let reply = decoder.next_reply(&engine).unwrap();
            assert_eq!((reply.kind, reply.id), (expected, id));
            assert!(
                matches!(&*decoder.slot.lock(), DecodeSlot::Idle(samples) if samples == &[0.0])
            );
        }
        assert_eq!(engine.observed.lock().len(), 1);
    }
}

#[test]
fn a_worker_reuses_one_pcm_allocation_across_window_sizes() {
    const LENGTHS: [usize; 5] = [1, 5_120, 240_000, 321, 64_000];
    for mode in [Framing::ImmediateStart, Framing::ExplicitStart] {
        let (reader, decoder) = mode.request_channel(240_000);
        let engine = WindowProbe::default();
        for (index, len) in LENGTHS.into_iter().enumerate() {
            let id = index as u64 + 1;
            let mut packet = mode
                .encode(Kind::Decode, id, len * size_of::<f32>())
                .unwrap()
                .to_vec();
            write_pcm(&vec![id as f32; len], |bytes| {
                packet.extend_from_slice(bytes);
                Ok(())
            })
            .unwrap();
            // EOF here marks the end of a single packet. Invoke the internal
            // reader so the disconnect path does not cancel the queued job.
            let stop = reader.read_requests(&mut packet.as_slice()).unwrap_err();
            assert_eq!(stop.kind(), io::ErrorKind::UnexpectedEof);
            let reply = decoder.next_reply(&engine).unwrap();
            assert_eq!((reply.kind, reply.id), (Kind::Transcript, id));
            let slot = decoder.slot.lock();
            let DecodeSlot::Idle(samples) = &*slot else {
                panic!("the worker kept the active request after its reply")
            };
            assert_eq!(samples.len(), len);
            assert!(samples.iter().all(|sample| *sample == 0.0));
        }
        let seen = engine.observed.lock();
        assert_eq!(
            seen.iter().map(|&(_, size)| size).collect::<Vec<_>>(),
            LENGTHS
        );
        let distinct = seen
            .iter()
            .map(|&(ptr, _)| ptr)
            .collect::<std::collections::HashSet<_>>();
        assert_eq!(
            distinct.len(),
            1,
            "each worker needs only one bounded PCM slot"
        );
    }
}
