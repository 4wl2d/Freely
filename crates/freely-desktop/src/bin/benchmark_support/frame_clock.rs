use anyhow::{ensure, Result};
use std::thread;
use std::time::{Duration, Instant};

const FRAME_INTERVAL: Duration = Duration::from_millis(20);
const MIN_INPUT_SPACING: Duration = Duration::from_millis(10);
const MAX_INPUT_LATENESS: Duration = Duration::from_millis(40);

pub(super) fn wait_for_frame(started: Instant, previous: Instant, frame: u32) -> Result<Instant> {
    let nominal = started + FRAME_INTERVAL * frame;
    let target = nominal.max(previous + MIN_INPUT_SPACING);
    if let Some(wait) = target.checked_duration_since(Instant::now()) {
        thread::sleep(wait);
    }
    let available = Instant::now();
    ensure!(
        available >= target,
        "paced audio frame {frame} woke before its target"
    );
    verify_observed(
        frame,
        previous.saturating_duration_since(started).as_secs_f64(),
        available.saturating_duration_since(started).as_secs_f64(),
    )?;
    Ok(available)
}

pub(super) fn verify_observed(frame: u32, previous: f64, elapsed: f64) -> Result<()> {
    let nominal = FRAME_INTERVAL.as_secs_f64() * f64::from(frame);
    let late = elapsed - nominal;
    let epsilon = 1e-8;
    ensure!(
        (-epsilon..=MAX_INPUT_LATENESS.as_secs_f64() + epsilon).contains(&late),
        "observed frame {frame} is outside its cadence: {:.3} ms late",
        late * 1000.0
    );
    ensure!(
        elapsed - previous + epsilon >= MIN_INPUT_SPACING.as_secs_f64(),
        "observed frame {frame} followed its predecessor too closely"
    );
    Ok(())
}
