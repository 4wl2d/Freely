//! System-wide monotonic time for cross-process deadlines and QA measurements.
//! An Instant is local to one process. All peers must use the same native
//! timebase, and an unavailable sample cannot authorize a time-limited action.

#[cfg(target_os = "macos")]
pub use freely_platform_mac::raw_uptime_ns as now_ns;
#[cfg(target_os = "windows")]
pub use freely_platform_win::performance_counter_ns as now_ns;

#[cfg(target_os = "macos")]
pub const NAME: &str = "macos_uptime_raw";
#[cfg(target_os = "windows")]
pub const NAME: &str = "windows_qpc";

#[cfg(test)]
mod tests {
    #[test]
    fn samples_are_nonzero_and_do_not_go_backwards() {
        let first = super::now_ns().unwrap();
        assert!(first > 0);
        assert!(first <= super::now_ns().unwrap());
    }
}
