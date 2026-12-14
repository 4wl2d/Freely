//! Cross-process timestamps for audio capture, IPC and scene tracing.

/// Nanoseconds on the macOS raw uptime clock, excluding time asleep.
/// Returns None when the system call fails or produces an unusable timestamp.
pub fn raw_uptime_ns() -> Option<u64> {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    if unsafe { libc::clock_gettime(libc::CLOCK_UPTIME_RAW, &mut time) } != 0 {
        return None;
    }
    u64::try_from(time.tv_sec)
        .ok()?
        .checked_mul(1_000_000_000)?
        .checked_add(u64::try_from(time.tv_nsec).ok()?)
        .filter(|ns| *ns != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_uptime_is_positive_and_monotonic() {
        let first = raw_uptime_ns().unwrap();
        assert!(first > 0);
        assert!(raw_uptime_ns().unwrap() >= first);
    }
}
