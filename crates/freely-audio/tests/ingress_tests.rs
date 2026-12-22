use freely_audio::{
    mixdown_f32_interleaved, mixdown_f32_planar, mixdown_i16_interleaved, mixdown_i32_interleaved,
    AudioIngress, AudioIngressBatch, CapturedAudioLoss, LOCAL_QUEUE_SECONDS,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[test]
fn ingress_bounds_and_measures_every_dropped_newest_frame() {
    let ingress = AudioIngress::new(2.0);
    for index in 0..50 {
        ingress.offer(&vec![0.25f32; 1_600], 16_000.0, (index as f64) / 10.0);
    }
    let snapshot = ingress.snapshot();
    assert!(snapshot.queued_seconds <= 2.00001);
    assert!((snapshot.queued_seconds + snapshot.dropped_seconds - 5.0).abs() < 0.00001);
    let frames = ingress.drain();
    assert_eq!(frames.first().unwrap().timestamp, 0.0);
    assert!(frames.last().unwrap().timestamp < 2.0);
    assert_eq!(ingress.snapshot().queued_seconds, 0.0);
}

#[test]
fn a_local_backlog_holds_every_device_buffer_until_its_limit() {
    let ingress = AudioIngress::new(LOCAL_QUEUE_SECONDS);
    let buffers = (LOCAL_QUEUE_SECONDS * 100.0) as u32;
    for index in 0..=buffers {
        ingress.offer(&[0.25; 480], 48_000.0, f64::from(index) / 100.0);
    }
    let batch = ingress.drain_batch();
    assert_eq!(batch.frames.len(), buffers as usize);
    assert_eq!(batch.losses.len(), 1);
    assert!((ingress.snapshot().dropped_seconds - 0.01).abs() < 1e-9);
}

#[test]
fn no_audio_accepted_after_close() {
    let ingress = AudioIngress::default();
    ingress.offer(&[0.0, 1.0], 16_000.0, 0.0);
    ingress.close();
    ingress.offer(&[0.0, 1.0], 16_000.0, 1.0);
    assert!(ingress.drain().is_empty());
}

#[test]
fn sources_have_independent_bounded_state() {
    let local = AudioIngress::default();
    let remote = AudioIngress::default();
    local.offer(&vec![0.1f32; 16_000], 16_000.0, 1.0);
    remote.offer(&vec![0.9f32; 16_000], 16_000.0, 1.0);
    assert_eq!(local.drain()[0].samples[0], 0.1);
    assert_eq!(remote.drain()[0].samples[0], 0.9);
}

#[test]
fn interleaved_mixdown_converts_complete_frames_with_their_native_scale() {
    let mut mono = [0.0; 3];
    mixdown_i16_interleaved(&[i16::MIN, 0, 16_384, 16_384, 123], 2, &mut mono);
    assert_eq!(mono, [-0.5, 0.5, 0.0]);
    mixdown_i32_interleaved(&[i32::MIN, 0, 1 << 30, 0], 2, &mut mono);
    assert_eq!(mono, [-0.5, 0.25, 0.0]);
    mixdown_f32_interleaved(&[f32::NAN, 0.5, 0.0, 0.0, 1.0, 1.0], 2, &mut mono);
    assert_eq!(mono, [0.25, 0.0, 1.0]);
    mixdown_f32_interleaved(&[0.5], 0, &mut mono);
    assert_eq!(mono, [0.25, 0.0, 1.0]);
}

#[test]
fn copies_float_stereo_planar_before_native_buffer_is_released() {
    let mut ch0 = vec![0.2f32; 1_024];
    let mut ch1 = vec![0.6f32; 1_024];
    let mut mono = vec![0.0f32; 1_024];
    mixdown_f32_planar(&[&ch0, &ch1], &mut mono);
    let ingress = AudioIngress::default();
    ingress.offer(&mono, 48_000.0, 40.0);
    ch0.fill(0.0);
    ch1.fill(0.0);
    mono.fill(0.0);
    assert!(ingress.snapshot().failure.is_none());
    let frame = ingress.drain().remove(0);
    assert_eq!(frame.samples.len(), 1_024);
    assert!((frame.samples[0] - 0.4).abs() < 0.0001);
    assert_eq!(frame.timestamp, 40.0);
    assert_eq!(frame.sample_rate, 48_000.0);
}

#[test]
fn low_backlog_producer_has_zero_loss_while_consumer_and_diagnostics_run_concurrently() {
    let ingress = Arc::new(AudioIngress::new(2.0));
    let complete = Arc::new(AtomicBool::new(false));
    let count = 20_000usize;

    let ing_p = Arc::clone(&ingress);
    let comp_p = Arc::clone(&complete);
    let producer = std::thread::spawn(move || {
        for index in 0..count {
            while ing_p.snapshot().queued_seconds >= 0.05 {
                std::thread::yield_now();
            }
            let samples = [index as f32 / count as f32; 160];
            ing_p.offer(&samples, 16_000.0, (index as f64) / 100.0);
        }
        comp_p.store(true, Ordering::Release);
    });

    let ing_d = Arc::clone(&ingress);
    let comp_d = Arc::clone(&complete);
    let diagnostics = std::thread::spawn(move || {
        let mut samples = 0usize;
        while !comp_d.load(Ordering::Acquire) {
            let _ = ing_d.snapshot();
            samples += 1;
            if samples.is_multiple_of(64) {
                std::thread::yield_now();
            }
        }
        samples
    });

    let mut delivered_samples = 0usize;
    let mut previous_sequence = 0u64;
    let mut ordered = true;
    let mut measured_loss = 0.0f64;

    while !complete.load(Ordering::Acquire) {
        let batch = ingress.drain_batch();
        for frame in batch.frames {
            ordered = ordered && frame.sequence == previous_sequence + 1;
            previous_sequence = frame.sequence;
            let expected = (frame.sequence - 1) as f32 / count as f32;
            assert!(frame.samples.iter().all(|sample| *sample == expected));
            delivered_samples += frame.samples.len();
        }
        measured_loss += batch.losses.iter().map(|l| l.duration).sum::<f64>();
        std::thread::yield_now();
    }
    producer.join().unwrap();
    let final_batch = ingress.drain_batch();
    for frame in final_batch.frames {
        ordered = ordered && frame.sequence == previous_sequence + 1;
        previous_sequence = frame.sequence;
        let expected = (frame.sequence - 1) as f32 / count as f32;
        assert!(frame.samples.iter().all(|sample| *sample == expected));
        delivered_samples += frame.samples.len();
    }
    measured_loss += final_batch.losses.iter().map(|l| l.duration).sum::<f64>();
    assert!(diagnostics.join().unwrap() > 0);
    assert_eq!(delivered_samples, count * 160);
    assert!(ordered);
    assert_eq!(measured_loss, 0.0);
    assert_eq!(ingress.snapshot().dropped_seconds, 0.0);
    assert_eq!(ingress.snapshot().received_frames, count as u64);
    assert_eq!(ingress.snapshot().queued_seconds, 0.0);
    assert!(ingress.snapshot().failure.is_none());
    ingress.close();
}

#[test]
fn concurrent_overflow_and_drain_partition_the_source_timeline() {
    const FRAMES: usize = 10_000;
    const FRAME_DURATION: f64 = 0.01;
    let ingress = Arc::new(AudioIngress::new(2.0 * FRAME_DURATION));
    let offer = |capture: &AudioIngress, index: usize| {
        capture.offer(&[0.1; 160], 16_000.0, index as f64 * FRAME_DURATION);
    };
    // Force a loss before the concurrent part regardless of host scheduling.
    for index in 0..3 {
        offer(&ingress, index);
    }
    let capture = ingress.clone();
    let producer = std::thread::spawn(move || {
        for index in 3..FRAMES {
            offer(&capture, index);
        }
    });

    let mut batch = AudioIngressBatch::default();
    let mut accounted = 0.0;
    let mut lost = 0.0;
    let mut drain = || {
        ingress.drain_batch_into(&mut batch);
        let mut end = accounted;
        let mut duration = 0.0;
        for frame in &batch.frames {
            assert!(frame.timestamp + 1e-8 >= accounted);
            end = end.max(frame.timestamp + frame.duration());
            duration += frame.duration();
        }
        for loss in &batch.losses {
            assert!(loss.start_time + 1e-8 >= accounted);
            end = end.max(loss.end_time);
            duration += loss.duration;
            lost += loss.duration;
        }
        // Uniform timestamps mean no time can be omitted or charged twice.
        assert!((end - accounted - duration).abs() < 1e-8);
        accounted = end;
    };
    while !producer.is_finished() {
        drain();
        std::thread::yield_now();
    }
    producer.join().unwrap();
    drain();
    assert!((accounted - FRAMES as f64 * FRAME_DURATION).abs() < 1e-8);
    assert!(lost > 0.0);
    assert!((ingress.snapshot().dropped_seconds - lost).abs() < 1e-8);
    assert_eq!(ingress.snapshot().queued_seconds, 0.0);
}

#[test]
fn close_and_drain_can_race_publication_without_leaving_frames() {
    for _ in 0..100 {
        let ingress = Arc::new(AudioIngress::new(0.2));
        let started = Arc::new(AtomicBool::new(false));
        let ing_p = Arc::clone(&ingress);
        let st_p = Arc::clone(&started);
        let producer = std::thread::spawn(move || {
            let samples = vec![0.3f32; 320];
            for index in 0..300 {
                ing_p.offer(&samples, 16_000.0, (index as f64) / 50.0);
                if index == 0 {
                    st_p.store(true, Ordering::Release);
                }
            }
        });
        while !started.load(Ordering::Acquire) {
            std::thread::yield_now();
        }
        let _ = ingress.drain_batch();
        ingress.close();
        ingress.close();
        producer.join().unwrap();
        assert!(ingress.drain_batch().frames.is_empty());
        assert_eq!(ingress.snapshot().queued_seconds, 0.0);
        let received = ingress.snapshot().received_frames;
        ingress.offer(&[0.3], 16_000.0, 100.0);
        assert_eq!(ingress.snapshot().received_frames, received);
    }
}

#[test]
fn ingress_loss_intervals_carry_exact_duration_and_are_consumed_once() {
    let ingress = AudioIngress::new(0.2);
    for index in 0..5 {
        ingress.offer(&vec![0.1f32; 1_600], 16_000.0, 40.0 + (index as f64) / 10.0);
    }
    let mut batch = AudioIngressBatch::default();
    ingress.drain_batch_into(&mut batch);
    let lost_total: f64 = batch.losses.iter().map(|l| l.duration).sum();
    assert!((lost_total - 0.3).abs() < 0.00001);
    assert!((batch.losses[0].start_time - 40.2).abs() < 0.00001);
    assert!((batch.losses[0].end_time - 40.5).abs() < 0.00001);
    let ts: Vec<f64> = batch.frames.iter().map(|f| f.timestamp).collect();
    assert_eq!(ts, vec![40.0, 40.1]);
    ingress.offer(&[0.75; 320], 16_000.0, 40.5);
    ingress.drain_batch_into(&mut batch);
    assert_eq!(batch.frames.len(), 1);
    assert_eq!(batch.frames[0].samples, vec![0.75; 320]);
    assert_eq!(batch.frames[0].sequence, 6);
    assert!(batch.losses.is_empty());

    let oversized = AudioIngress::new(0.1);
    oversized.offer(&vec![0.1f32; 4_000], 16_000.0, 100.0);
    let lost = oversized.drain_batch();
    assert!(lost.frames.is_empty());
    assert_eq!(
        lost.losses,
        vec![CapturedAudioLoss {
            start_time: 100.0,
            end_time: 100.25,
            duration: 0.25,
        }]
    );
}
