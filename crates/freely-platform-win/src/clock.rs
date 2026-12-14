//! All processes sample the same performance counter. WASAPI packet stamps
//! already use this clock, expressed in units of 100 ns.

use std::sync::LazyLock;
use windows::core::{Error, Result, HRESULT};
use windows::Win32::Foundation::E_UNEXPECTED;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

fn sample() -> Result<(u64, u64)> {
    static FREQUENCY: LazyLock<std::result::Result<u64, HRESULT>> = LazyLock::new(|| {
        let mut frequency = 0;
        unsafe { QueryPerformanceFrequency(&mut frequency) }.map_err(|error| error.code())?;
        u64::try_from(frequency)
            .ok()
            .filter(|frequency| *frequency != 0)
            .ok_or(E_UNEXPECTED)
    });
    let frequency = (*FREQUENCY).map_err(Error::from_hresult)?;
    let mut count = 0;
    unsafe { QueryPerformanceCounter(&mut count) }?;
    let ticks = u64::try_from(count).map_err(|_| Error::from_hresult(E_UNEXPECTED))?;
    Ok((ticks, frequency))
}

/// Nanoseconds on the system-wide Windows performance counter.
pub fn performance_counter_ns() -> Option<u64> {
    let (ticks, frequency) = sample().ok()?;
    u64::try_from(u128::from(ticks) * 1_000_000_000 / u128::from(frequency)).ok()
}

/// Preserve the original HRESULT and avoid rounding the audio offset to nanoseconds.
pub(crate) fn performance_counter_seconds() -> Result<f64> {
    let (ticks, frequency) = sample()?;
    Ok(ticks as f64 / frequency as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_and_scene_timestamps_share_the_performance_counter() {
        let before = performance_counter_ns().unwrap() as f64 / 1e9;
        let audio = performance_counter_seconds().unwrap();
        let after = performance_counter_ns().unwrap() as f64 / 1e9;
        assert!(before <= audio + 1e-6 && audio <= after + 1e-6);
    }
}
