//! Allocation-free native PCM conversion. Callers own the mono scratch buffer.

pub fn mixdown_f32_planar(channels: &[&[f32]], out: &mut [f32]) {
    let ch_count = channels.len();
    if ch_count == 0 || out.is_empty() {
        return;
    }
    let scale = 1.0 / (ch_count as f32);
    out.fill(0.0);
    for ch in channels {
        let n = out.len().min(ch.len());
        for i in 0..n {
            let v = ch[i];
            if v.is_finite() {
                out[i] += v * scale;
            }
        }
    }
}

pub fn mixdown_f32_interleaved(interleaved: &[f32], channels: usize, out: &mut [f32]) {
    mixdown(interleaved, channels, out, 1.0, |sample| {
        if sample.is_finite() {
            sample
        } else {
            0.0
        }
    });
}

pub fn mixdown_i16_interleaved(interleaved: &[i16], channels: usize, out: &mut [f32]) {
    mixdown(interleaved, channels, out, 32_768.0, f32::from);
}

pub fn mixdown_i32_interleaved(interleaved: &[i32], channels: usize, out: &mut [f32]) {
    mixdown(interleaved, channels, out, 2_147_483_648.0, |sample| {
        sample as f32
    });
}

fn mixdown<T: Copy>(
    samples: &[T],
    channels: usize,
    out: &mut [f32],
    full_scale: f32,
    convert: impl Fn(T) -> f32,
) {
    if channels == 0 {
        return;
    }
    let scale = 1.0 / (full_scale * channels as f32);
    for (mono, frame) in out.iter_mut().zip(samples.chunks_exact(channels)) {
        let sum: f32 = frame.iter().copied().map(&convert).sum();
        *mono = sum * scale;
    }
}
